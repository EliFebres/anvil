//! The Anthropic Messages protocol, for Claude models.
//!
//! This is the second wire protocol behind the [`Provider`] trait. The loop
//! does not know which one it talks to: both take a [`CompletionRequest`]
//! and both answer with the same [`Event`]s. The module has two halves:
//! [`build_body`] turns a request into the JSON the API expects, and
//! [`MessagesDecoder`] turns the streamed answer back into events. Sending,
//! retrying and the deadline are shared with the other protocol
//! (`provider/http.rs`), so every request passes the egress check in
//! `net.rs`.
//!
//! Extended thinking is never requested, so no thinking block has to be
//! sent back with its signature.

use std::collections::BTreeMap;
use std::time::Duration;

use anvil_types::policy::ModelTarget;
use serde_json::{Value, json};

use super::credential::Credential;
use super::error::ProviderError;
use super::http::{self, Decoder, Items, StreamConfig};
use super::retry::RetryPolicy;
use super::sse::SseFrame;
use super::types::{
    CompletionRequest, Event, Message, StopReason, ToolCall, ToolSpec, Usage, is_strict_schema,
};
use super::{EventStream, Provider};
use crate::net::HttpClient;

/// The protocol version every request names in its `anthropic-version`
/// header.
pub const API_VERSION: &str = "2023-06-01";

/// The output cap sent when a request sets none. The API requires
/// `max_tokens` on every request.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 16_384;

/// A provider speaking `POST {base_url}/messages` with SSE streaming.
pub struct AnthropicProvider {
    /// HTTP client shared by every request.
    client: HttpClient,
    /// Full endpoint URL.
    url: String,
    /// The model's base URL; the key goes only to its host.
    base_url: String,
    /// What authenticates each request.
    credential: Credential,
    /// The model or deployment name as the server expects it.
    model: String,
    /// Deadline and retry policy.
    stream_cfg: StreamConfig,
}

impl AnthropicProvider {
    /// Creates the adapter.
    ///
    /// # Arguments
    ///
    /// * `target` - The model: its base URL, to which `/messages` is added,
    ///   and its name.
    /// * `credential` - What authenticates each request.
    /// * `client` - The HTTP client to use.
    ///
    /// # Returns
    ///
    /// The adapter.
    pub fn new(target: &ModelTarget, credential: Credential, client: HttpClient) -> Self {
        Self {
            client,
            url: format!("{}/messages", target.base_url.trim_end_matches('/')),
            base_url: target.base_url.clone(),
            credential,
            model: target.name.clone(),
            stream_cfg: StreamConfig {
                timeout: Duration::from_secs(super::REQUEST_TIMEOUT_S),
                policy: RetryPolicy::standard(),
            },
        }
    }
}

impl Provider for AnthropicProvider {
    fn complete(&self, request: CompletionRequest) -> EventStream {
        let body = build_body(&self.model, &request);
        let client = self.client.clone();
        let url = self.url.clone();
        let credential = self.credential.clone();
        let base_url = self.base_url.clone();
        let attempt = move |_attempt: u32| {
            let builder = client
                .post(&url)
                .header("anthropic-version", API_VERSION)
                .json(&body);
            http::send_attempt(builder, credential.clone(), base_url.clone())
        };
        http::start(self.stream_cfg.clone(), attempt, MessagesDecoder::default())
    }
}

/// Builds the JSON request body.
///
/// The system prompt is a top-level field, a tool result is a content
/// block of a user message, and a tool call is a content block of an
/// assistant message.
///
/// # Arguments
///
/// * `model` - The model or deployment name.
/// * `request` - The completion request.
///
/// # Returns
///
/// The body.
pub(crate) fn build_body(model: &str, request: &CompletionRequest) -> Value {
    let mut messages = Vec::new();
    for message in &request.messages {
        let (role, blocks) = match message {
            Message::User { text } => ("user", text_blocks(text)),
            Message::Assistant {
                text, tool_calls, ..
            } => ("assistant", assistant_blocks(text, tool_calls)),
            Message::ToolResults { results } => (
                "user",
                results
                    .iter()
                    .map(|result| {
                        json!({
                            "type": "tool_result",
                            "tool_use_id": result.call_id,
                            "content": result.content,
                            "is_error": result.is_error,
                        })
                    })
                    .collect(),
            ),
        };
        // The API refuses a message without content.
        if !blocks.is_empty() {
            messages.push(json!({"role": role, "content": blocks}));
        }
    }
    let mut body = json!({
        "model": model,
        "max_tokens": request.max_output_tokens.unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS),
        "stream": true,
        "messages": messages,
    });
    if !request.system.is_empty() {
        body["system"] = json!(request.system);
    }
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(request.tools.iter().map(tool_json).collect());
    }
    body
}

/// One text block, or none for empty text, which the API refuses.
fn text_blocks(text: &str) -> Vec<Value> {
    if text.is_empty() {
        Vec::new()
    } else {
        vec![json!({"type": "text", "text": text})]
    }
}

/// The blocks of an assistant turn: its text, then each tool call.
fn assistant_blocks(text: &str, tool_calls: &[ToolCall]) -> Vec<Value> {
    let mut blocks = text_blocks(text);
    for call in tool_calls {
        // The API takes the arguments as an object, not as serialized text.
        let input = serde_json::from_str::<Value>(&call.arguments_json)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        blocks.push(json!({
            "type": "tool_use",
            "id": call.id,
            "name": call.name,
            "input": input,
        }));
    }
    blocks
}

/// Renders one tool definition. A tool whose schema qualifies
/// ([`is_strict_schema`]) is sent as strict, which asks the server to hold
/// the model's arguments to the schema. Anvil checks the arguments itself
/// either way.
fn tool_json(tool: &ToolSpec) -> Value {
    let mut definition = json!({
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.parameters,
    });
    if is_strict_schema(&tool.parameters) {
        definition["strict"] = json!(true);
    }
    definition
}

/// A content block that is still streaming.
#[derive(Debug)]
enum OpenBlock {
    /// Visible text; its deltas are forwarded as they arrive.
    Text,
    /// Reasoning text; closed with [`Event::ReasoningEnd`].
    Thinking,
    /// A tool call whose arguments arrive as fragments of JSON text.
    ToolUse {
        /// The call's id.
        id: String,
        /// The tool's name.
        name: String,
        /// The argument fragments so far.
        arguments: String,
    },
}

/// Decoder state for one Messages stream.
#[derive(Debug, Default)]
pub(crate) struct MessagesDecoder {
    /// Open content blocks by their `index`.
    blocks: BTreeMap<u64, OpenBlock>,
    /// Token counts gathered from `message_start` and `message_delta`.
    usage: Usage,
    /// Whether any usage was reported.
    usage_seen: bool,
    /// The mapped `stop_reason`, held until `message_stop`.
    pending_stop: Option<StopReason>,
    /// Whether a terminal item was produced.
    done: bool,
}

impl Decoder for MessagesDecoder {
    fn on_frame(&mut self, frame: SseFrame) -> Items {
        if self.done {
            return Vec::new();
        }
        match serde_json::from_str::<Value>(&frame.data) {
            Ok(event) => self.on_event(&event),
            Err(error) => {
                self.done = true;
                vec![Err(ProviderError::malformed(format!(
                    "event is not JSON: {error}: {}",
                    frame.data
                )))]
            }
        }
    }

    fn on_end(&mut self) -> Items {
        if self.done {
            return Vec::new();
        }
        self.finish()
    }
}

impl MessagesDecoder {
    /// Converts one streamed event into loop events. The event's kind is
    /// its `type` field; an unknown kind is skipped, as the API asks.
    fn on_event(&mut self, event: &Value) -> Items {
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "message_start" => {
                if let Some(usage) = event.pointer("/message/usage") {
                    self.read_usage(usage);
                }
                Vec::new()
            }
            "content_block_start" => self.block_start(event),
            "content_block_delta" => self.block_delta(event),
            "content_block_stop" => self.block_stop(event),
            "message_delta" => {
                if let Some(usage) = event.get("usage") {
                    self.read_usage(usage);
                }
                if let Some(reason) = event.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.pending_stop = Some(stop_reason(reason));
                }
                Vec::new()
            }
            "message_stop" => self.finish(),
            "error" => {
                self.done = true;
                let error = event.get("error").unwrap_or(event);
                vec![Err(ProviderError::Api {
                    kind: text_of(error, "type").unwrap_or("error").to_owned(),
                    message: text_of(error, "message")
                        .map(str::to_owned)
                        .unwrap_or_else(|| error.to_string()),
                })]
            }
            _ => Vec::new(),
        }
    }

    /// Opens a content block. A text block may carry text already.
    fn block_start(&mut self, event: &Value) -> Items {
        let index = index_of(event);
        let Some(block) = event.get("content_block") else {
            return Vec::new();
        };
        let mut events = Vec::new();
        let open = match text_of(block, "type").unwrap_or("") {
            "text" => {
                if let Some(text) = text_of(block, "text").filter(|text| !text.is_empty()) {
                    events.push(Ok(Event::TextDelta(text.to_owned())));
                }
                OpenBlock::Text
            }
            "thinking" => OpenBlock::Thinking,
            "tool_use" => OpenBlock::ToolUse {
                id: text_of(block, "id").unwrap_or_default().to_owned(),
                name: text_of(block, "name").unwrap_or_default().to_owned(),
                arguments: String::new(),
            },
            _ => return events,
        };
        self.blocks.insert(index, open);
        events
    }

    /// Applies one delta to its open block.
    fn block_delta(&mut self, event: &Value) -> Items {
        let Some(delta) = event.get("delta") else {
            return Vec::new();
        };
        match (
            self.blocks.get_mut(&index_of(event)),
            text_of(delta, "type").unwrap_or(""),
        ) {
            (Some(OpenBlock::Text), "text_delta") => text_of(delta, "text")
                .filter(|text| !text.is_empty())
                .map(|text| vec![Ok(Event::TextDelta(text.to_owned()))])
                .unwrap_or_default(),
            (Some(OpenBlock::Thinking), "thinking_delta") => text_of(delta, "thinking")
                .filter(|text| !text.is_empty())
                .map(|text| vec![Ok(Event::ReasoningDelta(text.to_owned()))])
                .unwrap_or_default(),
            (Some(OpenBlock::ToolUse { arguments, .. }), "input_json_delta") => {
                arguments.push_str(text_of(delta, "partial_json").unwrap_or_default());
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Closes a block: a tool call is complete, a reasoning block ends.
    fn block_stop(&mut self, event: &Value) -> Items {
        match self.blocks.remove(&index_of(event)) {
            Some(OpenBlock::ToolUse {
                id,
                name,
                arguments,
            }) => vec![Ok(Event::ToolCall(ToolCall {
                id,
                name,
                arguments_json: if arguments.trim().is_empty() {
                    "{}".to_owned()
                } else {
                    arguments
                },
            }))],
            Some(OpenBlock::Thinking) => vec![Ok(Event::ReasoningEnd)],
            Some(OpenBlock::Text) | None => Vec::new(),
        }
    }

    /// Takes the counts a `usage` object carries. `message_delta` repeats
    /// the totals so far, so a later value replaces an earlier one.
    fn read_usage(&mut self, usage: &Value) {
        let count = |key: &str| usage.get(key).and_then(Value::as_u64);
        let fresh = count("input_tokens");
        let written = count("cache_creation_input_tokens");
        if fresh.is_some() || written.is_some() {
            // Tokens written to the cache are billed as input, so they
            // count as input here.
            self.usage.input = fresh.unwrap_or(0).saturating_add(written.unwrap_or(0));
        }
        if let Some(cached) = count("cache_read_input_tokens") {
            self.usage.cached = cached;
        }
        if let Some(output) = count("output_tokens") {
            self.usage.output = output;
        }
        self.usage_seen = true;
    }

    /// Ends the stream: usage, then `Done`, or an error when the server
    /// never said why it stopped.
    fn finish(&mut self) -> Items {
        self.done = true;
        let Some(stop_reason) = self.pending_stop.take() else {
            return vec![Err(ProviderError::malformed(
                "stream ended before stop_reason",
            ))];
        };
        let mut events = Vec::new();
        if self.usage_seen {
            events.push(Ok(Event::Usage(self.usage)));
        }
        events.push(Ok(Event::Done { stop_reason }));
        events
    }
}

/// Maps the API's `stop_reason` to the loop's.
fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" | "stop_sequence" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        other => StopReason::Other(other.to_owned()),
    }
}

/// The `index` of a content block event.
fn index_of(event: &Value) -> u64 {
    event.get("index").and_then(Value::as_u64).unwrap_or(0)
}

/// A string field of a JSON object.
fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::net::Egress;
    use crate::provider::credential::SecretHeader;
    use crate::provider::sse::SseParser;
    use crate::provider::types::ToolResult;
    use crate::test_support::model_policy;
    use anvil_types::policy::{Api, Role};

    fn request() -> CompletionRequest {
        CompletionRequest {
            system: "sys".to_owned(),
            messages: vec![
                Message::user("hi"),
                Message::Assistant {
                    text: "reading".to_owned(),
                    reasoning: Vec::new(),
                    tool_calls: vec![ToolCall {
                        id: "c1".to_owned(),
                        name: "read_file".to_owned(),
                        arguments_json: "{\"path\":\"a\"}".to_owned(),
                    }],
                },
                Message::ToolResults {
                    results: vec![ToolResult {
                        call_id: "c1".to_owned(),
                        content: "boom".to_owned(),
                        is_error: true,
                    }],
                },
            ],
            tools: vec![ToolSpec {
                name: "read_file".to_owned(),
                description: "Reads".to_owned(),
                parameters: json!({"type": "object"}),
            }],
            max_output_tokens: None,
        }
    }

    /// Runs a transcript of SSE text through the parser and the decoder.
    fn decode(transcript: &str) -> Items {
        let mut parser = SseParser::default();
        let mut decoder = MessagesDecoder::default();
        let mut items = Vec::new();
        for frame in parser.push(transcript.as_bytes()) {
            items.extend(decoder.on_frame(frame));
        }
        items.extend(decoder.on_end());
        items
    }

    fn frame(event: Value) -> String {
        format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().expect("a type")
        )
    }

    fn ok_events(items: Items) -> Vec<Event> {
        items
            .into_iter()
            .map(|item| item.expect("ok event"))
            .collect()
    }

    #[test]
    fn the_body_has_the_system_prompt_on_top_and_max_tokens_always() {
        let body = build_body("claude-deployment", &request());
        assert_eq!(
            body,
            json!({
                "model": "claude-deployment",
                "max_tokens": DEFAULT_MAX_OUTPUT_TOKENS,
                "stream": true,
                "system": "sys",
                "messages": [
                    {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                    {"role": "assistant", "content": [
                        {"type": "text", "text": "reading"},
                        {"type": "tool_use", "id": "c1", "name": "read_file",
                         "input": {"path": "a"}},
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "c1",
                         "content": "boom", "is_error": true},
                    ]},
                ],
                "tools": [
                    {"name": "read_file", "description": "Reads",
                     "input_schema": {"type": "object"}},
                ],
            })
        );
        let capped = CompletionRequest {
            max_output_tokens: Some(99),
            ..request()
        };
        assert_eq!(build_body("m", &capped)["max_tokens"], json!(99));
    }

    #[test]
    fn the_body_leaves_out_what_the_api_refuses_when_empty() {
        let request = CompletionRequest {
            system: String::new(),
            messages: vec![
                Message::user("go"),
                Message::Assistant {
                    text: String::new(),
                    reasoning: Vec::new(),
                    tool_calls: Vec::new(),
                },
                Message::Assistant {
                    text: String::new(),
                    reasoning: Vec::new(),
                    tool_calls: vec![ToolCall {
                        id: "c1".to_owned(),
                        name: "glob".to_owned(),
                        arguments_json: "not json".to_owned(),
                    }],
                },
            ],
            tools: Vec::new(),
            max_output_tokens: None,
        };
        let body = build_body("m", &request);
        assert!(body.get("system").is_none());
        assert!(body.get("tools").is_none());
        let messages = body["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 2, "the empty assistant turn is left out");
        assert_eq!(
            messages[1]["content"],
            json!([{"type": "tool_use", "id": "c1", "name": "glob", "input": {}}]),
            "arguments that are not an object become an empty object"
        );
    }

    #[test]
    fn a_streamed_text_turn_gives_deltas_usage_and_done() {
        let transcript = [
            frame(json!({"type": "message_start", "message": {"usage": {
                "input_tokens": 20, "cache_read_input_tokens": 100,
                "cache_creation_input_tokens": 5, "output_tokens": 1}}})),
            frame(json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}})),
            frame(json!({"type": "ping"})),
            frame(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "Hel"}})),
            frame(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "lo"}})),
            frame(json!({"type": "content_block_stop", "index": 0})),
            frame(json!({"type": "message_delta",
                "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 7}})),
            frame(json!({"type": "message_stop"})),
        ]
        .concat();
        assert_eq!(
            ok_events(decode(&transcript)),
            vec![
                Event::TextDelta("Hel".to_owned()),
                Event::TextDelta("lo".to_owned()),
                Event::Usage(Usage {
                    input: 25,
                    output: 7,
                    cached: 100
                }),
                Event::Done {
                    stop_reason: StopReason::EndTurn
                },
            ]
        );
    }

    #[test]
    fn a_streamed_tool_call_is_assembled_from_its_fragments() {
        let transcript = [
            frame(json!({"type": "message_start", "message": {"usage": {"input_tokens": 9}}})),
            frame(json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "thinking", "thinking": ""}})),
            frame(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "thinking_delta", "thinking": "Need the file."}})),
            frame(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "signature_delta", "signature": "abc"}})),
            frame(json!({"type": "content_block_stop", "index": 0})),
            frame(json!({"type": "content_block_start", "index": 1,
                "content_block": {"type": "tool_use", "id": "toolu_1",
                                  "name": "read_file", "input": {}}})),
            frame(json!({"type": "content_block_delta", "index": 1,
                "delta": {"type": "input_json_delta", "partial_json": "{\"path\": "}})),
            frame(json!({"type": "content_block_delta", "index": 1,
                "delta": {"type": "input_json_delta", "partial_json": "\"a.rs\"}"}})),
            frame(json!({"type": "content_block_stop", "index": 1})),
            frame(json!({"type": "content_block_start", "index": 2,
                "content_block": {"type": "tool_use", "id": "toolu_2",
                                  "name": "glob", "input": {}}})),
            frame(json!({"type": "content_block_stop", "index": 2})),
            frame(json!({"type": "message_delta",
                "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 30}})),
            frame(json!({"type": "message_stop"})),
        ]
        .concat();
        assert_eq!(
            ok_events(decode(&transcript)),
            vec![
                Event::ReasoningDelta("Need the file.".to_owned()),
                Event::ReasoningEnd,
                Event::ToolCall(ToolCall {
                    id: "toolu_1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments_json: "{\"path\": \"a.rs\"}".to_owned(),
                }),
                Event::ToolCall(ToolCall {
                    id: "toolu_2".to_owned(),
                    name: "glob".to_owned(),
                    arguments_json: "{}".to_owned(),
                }),
                Event::Usage(Usage {
                    input: 9,
                    output: 30,
                    cached: 0
                }),
                Event::Done {
                    stop_reason: StopReason::ToolUse
                },
            ]
        );
    }

    #[test]
    fn every_stop_reason_maps() {
        for (reason, expected) in [
            ("end_turn", StopReason::EndTurn),
            ("stop_sequence", StopReason::EndTurn),
            ("tool_use", StopReason::ToolUse),
            ("max_tokens", StopReason::MaxTokens),
            ("refusal", StopReason::Other("refusal".to_owned())),
            ("pause_turn", StopReason::Other("pause_turn".to_owned())),
        ] {
            let transcript = [
                frame(json!({"type": "message_delta", "delta": {"stop_reason": reason}})),
                frame(json!({"type": "message_stop"})),
            ]
            .concat();
            assert_eq!(
                ok_events(decode(&transcript)),
                vec![Event::Done {
                    stop_reason: expected
                }],
                "{reason}"
            );
        }
    }

    #[test]
    fn an_error_event_in_the_stream_ends_it_with_an_api_error() {
        let transcript = [
            frame(json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": "partial"}})),
            frame(json!({"type": "error",
                "error": {"type": "overloaded_error", "message": "Overloaded"}})),
            frame(json!({"type": "message_stop"})),
        ]
        .concat();
        assert_eq!(
            decode(&transcript),
            vec![
                Ok(Event::TextDelta("partial".to_owned())),
                Err(ProviderError::Api {
                    kind: "overloaded_error".to_owned(),
                    message: "Overloaded".to_owned(),
                }),
            ]
        );
    }

    #[test]
    fn a_stream_that_ends_early_or_is_not_json_is_malformed() {
        let cut_short = frame(json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": "x"}}));
        assert!(matches!(
            decode(&cut_short).last(),
            Some(Err(ProviderError::Malformed { .. }))
        ));
        assert!(matches!(
            decode("data: <html>\n\n").as_slice(),
            [Err(ProviderError::Malformed { .. })]
        ));
        // The server may close the connection without `message_stop` once
        // it has said why it stopped.
        let no_stop = frame(json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}}));
        assert_eq!(
            ok_events(decode(&no_stop)),
            vec![Event::Done {
                stop_reason: StopReason::EndTurn
            }]
        );
    }

    #[tokio::test]
    async fn a_request_goes_to_the_messages_path_with_the_version_and_the_key() {
        let server = MockServer::start().await;
        let answer = [
            frame(json!({"type": "message_start", "message": {"usage": {"input_tokens": 3}}})),
            frame(json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}})),
            frame(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "pong"}})),
            frame(json!({"type": "content_block_stop", "index": 0})),
            frame(json!({"type": "message_delta",
                "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}})),
            frame(json!({"type": "message_stop"})),
        ]
        .concat();
        Mock::given(method("POST"))
            .and(path("/anthropic/v1/messages"))
            .and(header("anthropic-version", API_VERSION))
            .and(header("x-api-key", "k1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(answer),
            )
            .mount(&server)
            .await;
        let base = format!("{}/anthropic/v1", server.uri());
        let egress = Egress::from_model(&model_policy(&base)).expect("usable");
        let client = crate::net::http_client(&egress, Duration::from_secs(5)).expect("a client");
        let target = ModelTarget {
            role: Role::Planner,
            api: Api::Anthropic,
            base_url: base,
            name: "claude-deployment".to_owned(),
            context_window: 200_000,
        };
        let credential = Credential::Static(SecretHeader {
            name: "x-api-key",
            value: "k1".to_owned(),
            secret: "k1".to_owned(),
        });
        let provider = AnthropicProvider::new(&target, credential, client);
        let events: Vec<_> = provider.complete(request()).collect().await;
        assert_eq!(
            ok_events(events),
            vec![
                Event::TextDelta("pong".to_owned()),
                Event::Usage(Usage {
                    input: 3,
                    output: 1,
                    cached: 0
                }),
                Event::Done {
                    stop_reason: StopReason::EndTurn
                },
            ]
        );
        let sent = server.received_requests().await.expect("recorded");
        let body: Value = serde_json::from_slice(&sent[0].body).expect("a JSON body");
        assert_eq!(body["model"], "claude-deployment");
        assert_eq!(body["system"], "sys");
    }
}
