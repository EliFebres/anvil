//! The model provider: one trait, the two wire protocols behind it (the
//! OpenAI-compatible one in `openai`, the Anthropic Messages one in
//! `anthropic`), and the wrappers that make them retry, time out and
//! respect a budget.
//!
//! [`from_policy`] builds the whole stack for one model of the policy's
//! `[model]` table.
//! Tests use a scripted provider (`fake`) and never touch the network; it
//! is compiled only for tests, so the shipped binary cannot select it.

pub mod anthropic;
pub mod budget;
pub mod credential;
pub mod error;
#[cfg(any(test, feature = "test-support"))]
pub mod fake;
mod http;
pub mod models;
pub mod openai;
pub mod retry;
pub mod sse;
pub mod text_tools;
pub mod types;

use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anvil_types::policy::{Api, ModelPolicy, ModelTarget, ToolCalls};
use futures_util::Stream;

pub use crate::net::Egress;

pub use anthropic::AnthropicProvider;
pub use budget::{Budgeted, SharedBudget, TokenBudget};
pub use credential::{Credential, SecretHeader};
pub use error::ProviderError;
#[cfg(any(test, feature = "test-support"))]
pub use fake::{FakeProvider, Script};
pub use openai::OpenAiProvider;
pub use text_tools::TextTools;
pub use types::{
    CompletionRequest, Event, Message, ReasoningBlock, StopReason, ToolCall, ToolResult, ToolSpec,
    Usage,
};

/// The stream a completion produces.
///
/// Yields zero or more non-terminal events, then exactly one terminal item,
/// either `Ok(Event::Done)` or `Err`, then ends.
pub type EventStream = Pin<Box<dyn Stream<Item = Result<Event, ProviderError>> + Send + 'static>>;

/// Something that turns a request into a stream of events.
///
/// The method is synchronous so the trait is usable as `dyn Provider`; the
/// work happens inside the returned stream.
pub trait Provider: Send + Sync {
    /// Starts one completion.
    ///
    /// # Arguments
    ///
    /// * `request` - The prompt, history and tools.
    ///
    /// # Returns
    ///
    /// The event stream; see [`EventStream`] for its contract.
    fn complete(&self, request: CompletionRequest) -> EventStream;
}

impl<P: Provider + ?Sized> Provider for Box<P> {
    fn complete(&self, request: CompletionRequest) -> EventStream {
        (**self).complete(request)
    }
}

impl<P: Provider + ?Sized> Provider for Arc<P> {
    fn complete(&self, request: CompletionRequest) -> EventStream {
        (**self).complete(request)
    }
}

/// How long to wait for a TCP connection before giving up on an attempt.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Wall-clock seconds allowed for one completion, streaming and retries
/// included.
pub const REQUEST_TIMEOUT_S: u64 = 600;

/// How many times a request is retried on HTTP 429 or 5xx.
pub const MAX_RETRIES: u32 = 4;

/// Builds the provider stack for one of the policy's models.
///
/// The result is the adapter for the model's route (OpenAI-compatible or
/// Anthropic Messages) wrapped in [`Budgeted`]. Under `[model] tool_calls
/// = "text"` an OpenAI-route adapter is wrapped in [`TextTools`] first, so
/// the tools ride in the prompt and a call the model writes as a fenced
/// block becomes a tool call.
///
/// # Arguments
///
/// * `model` - The policy's `[model]` table.
/// * `target` - The model to build for, one of `model.targets()`.
/// * `budget` - The session's token budget.
/// * `egress` - Where requests may go and how connections are made. The
///   model's address is checked here, before the key is read, and every
///   request is checked again when it is sent.
///
/// # Returns
///
/// The provider.
///
/// # Errors
///
/// [`ProviderError::Refused`] when `egress` does not allow the address,
/// [`ProviderError::MissingApiKey`] when the policy names a key variable
/// that is unset or empty, or [`ProviderError::Transport`] when the HTTP
/// client cannot be built (such as an unreadable `[model] ca_bundle`).
pub fn from_policy(
    model: &ModelPolicy,
    target: &ModelTarget,
    budget: SharedBudget,
    egress: &Egress,
) -> Result<Box<dyn Provider>, ProviderError> {
    egress
        .check(&target.base_url)
        .map_err(|error| ProviderError::Refused {
            detail: error.to_string(),
        })?;
    let credential = match &model.api_key_env {
        Some(env) => Credential::static_key(model, target.api, read_api_key(env)?),
        None => Credential::None,
    };
    build(model, target, credential, budget, egress)
}

/// Reads the API key from the one environment variable the policy names.
///
/// # Arguments
///
/// * `env` - The variable's name, the policy's `[model] api_key_env`.
///
/// # Returns
///
/// The key.
///
/// # Errors
///
/// [`ProviderError::MissingApiKey`] when the variable is unset or empty.
pub fn read_api_key(env: &str) -> Result<String, ProviderError> {
    match anvil_types::process_env::read(env) {
        Some(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(ProviderError::MissingApiKey {
            env: env.to_owned(),
        }),
    }
}

/// Builds the provider stack with an explicit credential.
pub(crate) fn build(
    model: &ModelPolicy,
    target: &ModelTarget,
    credential: Credential,
    budget: SharedBudget,
    egress: &Egress,
) -> Result<Box<dyn Provider>, ProviderError> {
    let client = crate::net::http_client(egress, CONNECT_TIMEOUT)
        .map_err(|error| ProviderError::transport(error.to_string()))?;
    Ok(match (target.api, model.tool_calls) {
        (Api::Anthropic, _) => Box::new(Budgeted::new(
            AnthropicProvider::new(target, credential, client),
            budget,
        )),
        (Api::Openai, ToolCalls::Native) => Box::new(Budgeted::new(
            OpenAiProvider::new(target, credential, client),
            budget,
        )),
        (Api::Openai, ToolCalls::Text) => Box::new(Budgeted::new(
            TextTools::new(OpenAiProvider::new(target, credential, client)),
            budget,
        )),
    })
}

/// Locks a mutex, recovering the data if another holder panicked.
pub(crate) fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::model_policy;

    /// The one model of a single-model table.
    fn target(model: &ModelPolicy) -> ModelTarget {
        model.targets().expect("a usable table").executor
    }

    #[test]
    fn a_named_key_variable_that_is_not_set_is_a_missing_api_key() {
        let model = ModelPolicy {
            api_key_env: Some("ANVIL_TEST_KEY_THAT_IS_NEVER_SET".to_owned()),
            ..model_policy("http://localhost:8000/v1")
        };
        let egress = Egress::from_model(&model).expect("usable");
        let result = from_policy(&model, &target(&model), TokenBudget::shared(10), &egress);
        assert!(matches!(
            result,
            Err(ProviderError::MissingApiKey { env }) if env == "ANVIL_TEST_KEY_THAT_IS_NEVER_SET"
        ));
    }

    #[test]
    fn a_policy_without_a_key_variable_builds_a_provider_that_sends_no_key() {
        let model = model_policy("http://localhost:8000/v1");
        let egress = Egress::from_model(&model).expect("usable");
        assert!(from_policy(&model, &target(&model), TokenBudget::shared(10), &egress).is_ok());
    }

    #[test]
    fn an_endpoint_the_rules_do_not_allow_is_refused_before_the_key_is_read() {
        let model = ModelPolicy {
            api_key_env: Some("ANVIL_TEST_KEY_THAT_IS_NEVER_SET".to_owned()),
            ..model_policy("http://localhost:8000/v1")
        };
        let elsewhere =
            Egress::from_model(&model_policy("http://localhost:8001/v1")).expect("usable");
        let result = from_policy(&model, &target(&model), TokenBudget::shared(10), &elsewhere);
        assert!(
            matches!(result, Err(ProviderError::Refused { .. })),
            "refused, not a missing key"
        );
    }

    #[tokio::test]
    async fn a_provider_redirected_elsewhere_sends_its_key_nowhere_else() {
        use futures_util::StreamExt;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let home = MockServer::start().await;
        let other = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/v1/chat/completions", other.uri())),
            )
            .mount(&home)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&other)
            .await;
        let model = model_policy(&format!("{}/v1", home.uri()));
        let egress = Egress::from_model(&model).expect("usable");
        let provider = build(
            &model,
            &target(&model),
            Credential::static_key(&model, Api::Openai, "k1".to_owned()),
            TokenBudget::shared(1000),
            &egress,
        )
        .expect("builds");
        let items: Vec<_> = provider
            .complete(CompletionRequest::default())
            .collect()
            .await;
        assert!(
            matches!(
                items.last(),
                Some(Err(ProviderError::Http { status: 302, .. }))
            ),
            "{items:?}"
        );
        let sent = home.received_requests().await.expect("recorded");
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0]
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok()),
            Some("Bearer k1"),
            "the key went to its own host"
        );
        let leaked = other.received_requests().await.expect("recorded");
        assert!(leaked.is_empty(), "the other host received nothing");
    }

    /// Sends one request with a tool through the provider a policy builds,
    /// against a server that answers with a fenced call in plain text.
    /// Returns the request body the server received and the events.
    async fn round_trip(
        tool_calls: ToolCalls,
    ) -> (serde_json::Value, Vec<Result<Event, ProviderError>>) {
        use futures_util::StreamExt;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let fenced =
            "```tool\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.txt\"}}\n```";
        let chunk = |delta: serde_json::Value, finish: Option<&str>| {
            format!(
                "data: {}\n\n",
                serde_json::json!({"choices": [{"delta": delta, "finish_reason": finish}]})
            )
        };
        let body = format!(
            "{}{}data: [DONE]\n\n",
            chunk(serde_json::json!({ "content": fenced }), None),
            chunk(serde_json::json!({}), Some("stop"))
        );
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;
        let model = ModelPolicy {
            tool_calls,
            ..model_policy(&format!("{}/v1", server.uri()))
        };
        let egress = Egress::from_model(&model).expect("usable");
        let provider = from_policy(&model, &target(&model), TokenBudget::shared(1000), &egress)
            .expect("builds");
        let request = CompletionRequest {
            system: "You are a test.".to_owned(),
            messages: vec![Message::user("read a.txt")],
            tools: vec![ToolSpec {
                name: "read_file".to_owned(),
                description: "Reads a file.".to_owned(),
                parameters: serde_json::json!({"type": "object"}),
            }],
            max_output_tokens: None,
        };
        let events: Vec<_> = provider.complete(request).collect().await;
        let sent = server.received_requests().await.expect("recorded");
        assert_eq!(sent.len(), 1);
        let body = serde_json::from_slice(&sent[0].body).expect("a JSON body");
        (body, events)
    }

    #[tokio::test]
    async fn tool_calls_text_wraps_the_provider_and_native_does_not() {
        let (body, events) = round_trip(ToolCalls::Text).await;
        assert!(
            body.get("tools").is_none(),
            "no tool is sent in the API's own field: {body}"
        );
        let prompt = body.to_string();
        assert!(
            prompt.contains("You cannot call tools natively"),
            "{prompt}"
        );
        assert!(prompt.contains("## read_file"), "{prompt}");
        let calls: Vec<&ToolCall> = events
            .iter()
            .filter_map(|event| match event {
                Ok(Event::ToolCall(call)) => Some(call),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1, "the fenced block became a call: {events:?}");
        assert_eq!(calls[0].name, "read_file");
        assert!(calls[0].arguments_json.contains("a.txt"));

        let (body, events) = round_trip(ToolCalls::Native).await;
        assert_eq!(body["tools"][0]["function"]["name"], "read_file", "{body}");
        assert!(!body.to_string().contains("You cannot call tools natively"));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Ok(Event::ToolCall(_)))),
            "natively, text stays text: {events:?}"
        );
    }

    #[tokio::test]
    async fn boxed_provider_is_provider() {
        use futures_util::StreamExt;
        let boxed: Box<dyn Provider> =
            Box::new(FakeProvider::new(vec![FakeProvider::text_turn("x")]));
        let shared: Arc<dyn Provider> =
            Arc::new(FakeProvider::new(vec![FakeProvider::text_turn("y")]));
        let wrapped = Budgeted::new(boxed, TokenBudget::shared(100));
        let items: Vec<_> = wrapped
            .complete(CompletionRequest::default())
            .collect()
            .await;
        assert_eq!(items[0], Ok(Event::TextDelta("x".to_owned())));
        let items: Vec<_> = shared
            .complete(CompletionRequest::default())
            .collect()
            .await;
        assert_eq!(items[0], Ok(Event::TextDelta("y".to_owned())));
    }
}
