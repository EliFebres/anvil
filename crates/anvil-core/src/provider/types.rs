//! Data that crosses the provider boundary: requests in, events out.
//!
//! Request types derive `Serialize` and `Deserialize` so a session transcript
//! can be persisted as JSONL without a second set of types.

use serde::{Deserialize, Serialize};

/// One completion request, independent of wire protocol.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CompletionRequest {
    /// The system prompt. Empty means none.
    pub system: String,
    /// The conversation so far, oldest first.
    pub messages: Vec<Message>,
    /// Tools the model may call. Empty means none.
    pub tools: Vec<ToolSpec>,
    /// Cap on output tokens for this request; `None` uses the provider's own cap.
    pub max_output_tokens: Option<u32>,
}

/// One turn of the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Message {
    /// Text from the user.
    User {
        /// The message text.
        text: String,
    },
    /// A turn produced by the model.
    Assistant {
        /// Visible text, possibly empty when the turn is only tool calls.
        text: String,
        /// Reasoning blocks in the order they were produced.
        reasoning: Vec<ReasoningBlock>,
        /// Tool calls requested by the model, in order.
        tool_calls: Vec<ToolCall>,
    },
    /// Results for every tool call of the preceding assistant turn.
    ToolResults {
        /// One result per call, in call order.
        results: Vec<ToolResult>,
    },
}

impl Message {
    /// Builds a user message.
    ///
    /// # Arguments
    ///
    /// * `text` - The message text.
    ///
    /// # Returns
    ///
    /// A [`Message::User`].
    pub fn user(text: impl Into<String>) -> Self {
        Self::User { text: text.into() }
    }
}

/// A reasoning block emitted by the model.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReasoningBlock {
    /// The reasoning text.
    pub text: String,
}

/// A tool call requested by the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Provider-assigned id, echoed back in the matching [`ToolResult`].
    pub id: String,
    /// Name of the tool to run.
    pub name: String,
    /// Arguments as a JSON object, serialized.
    pub arguments_json: String,
}

/// The outcome of running one tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    /// The [`ToolCall::id`] this answers.
    pub call_id: String,
    /// Text returned to the model.
    pub content: String,
    /// Whether the tool failed.
    pub is_error: bool,
}

/// A tool definition offered to the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Tool name, unique within a request.
    pub name: String,
    /// What the tool does, for the model.
    pub description: String,
    /// JSON Schema of the arguments object.
    pub parameters: serde_json::Value,
}

/// Whether a tool's argument schema can be enforced by a provider's strict
/// mode: it accepts no argument it does not name, requires every one it
/// names, and uses no numeric bound or format.
///
/// # Arguments
///
/// * `schema` - The JSON Schema of the arguments object.
///
/// # Returns
///
/// `true` when the adapters may send the tool as strict.
pub fn is_strict_schema(schema: &serde_json::Value) -> bool {
    let closed = schema.get("additionalProperties") == Some(&serde_json::Value::Bool(false));
    let Some(properties) = schema.get("properties").and_then(|value| value.as_object()) else {
        return false;
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(|value| value.as_array())
        .map(|names| names.iter().filter_map(|name| name.as_str()).collect())
        .unwrap_or_default();
    let simple = properties.iter().all(|(name, property)| {
        required.contains(&name.as_str())
            && matches!(
                property.get("type").and_then(|kind| kind.as_str()),
                Some("string" | "integer" | "boolean")
            )
            && ["minimum", "maximum", "format", "pattern"]
                .iter()
                .all(|keyword| property.get(keyword).is_none())
    });
    closed && simple
}

/// Why the model stopped generating.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model finished its turn.
    EndTurn,
    /// The model wants tool results before continuing.
    ToolUse,
    /// Output hit the token cap.
    MaxTokens,
    /// Any other provider-specific reason, verbatim.
    Other(String),
}

/// Token counts for one completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    /// Prompt tokens that were not served from cache.
    pub input: u64,
    /// Generated tokens.
    pub output: u64,
    /// Prompt tokens served from cache.
    pub cached: u64,
}

impl Usage {
    /// Sums every token this completion consumed.
    ///
    /// # Returns
    ///
    /// `input + output + cached`, saturating.
    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cached)
    }

    /// Tokens weighted by what they cost, which every token budget counts.
    ///
    /// Cache reads are billed at about a tenth of uncached input, so a
    /// mostly-cached session would otherwise hit its budget at a fraction of
    /// what it was meant to spend.
    ///
    /// # Returns
    ///
    /// `input + output + cached / 10`, saturating.
    pub fn weighted(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cached / 10)
    }
}

/// One item of a completion stream.
///
/// A stream yields zero or more non-terminal events and then exactly one
/// [`Event::Done`] or one error. [`Event::Usage`] appears at most once and
/// always before `Done`. [`Event::ToolCall`] is always complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A fragment of visible text.
    TextDelta(String),
    /// A fragment of reasoning text.
    ReasoningDelta(String),
    /// The end of a reasoning block.
    ReasoningEnd,
    /// A complete tool call.
    ToolCall(ToolCall),
    /// Token usage for the whole completion.
    Usage(Usage),
    /// The request was re-sent after retryable failures. Sent at most once,
    /// before any content, and only when at least one retry happened.
    Retried {
        /// How many retries preceded the successful attempt.
        retries: u32,
    },
    /// The completion finished.
    Done {
        /// Why the model stopped.
        stop_reason: StopReason,
    },
}

impl Event {
    /// Whether this event ends the stream.
    ///
    /// # Returns
    ///
    /// `true` for [`Event::Done`].
    pub fn is_terminal(&self) -> bool {
        matches!(self, Event::Done { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_weighted_counts_cached_at_a_tenth() {
        let usage = Usage {
            input: 151_527,
            output: 25_794,
            cached: 1_767_875,
        };
        assert_eq!(usage.weighted(), 151_527 + 25_794 + 176_787);
        let max = Usage {
            input: u64::MAX,
            output: 1,
            cached: 0,
        };
        assert_eq!(max.weighted(), u64::MAX);
    }

    #[test]
    fn usage_total_saturates() {
        let usage = Usage {
            input: u64::MAX,
            output: 1,
            cached: 1,
        };
        assert_eq!(usage.total(), u64::MAX);
        assert_eq!(
            Usage {
                input: 1,
                output: 2,
                cached: 3
            }
            .total(),
            6
        );
    }

    #[test]
    fn message_round_trips_through_json() {
        let message = Message::Assistant {
            text: "hi".to_owned(),
            reasoning: vec![ReasoningBlock {
                text: "why".to_owned(),
            }],
            tool_calls: vec![ToolCall {
                id: "c1".to_owned(),
                name: "read_file".to_owned(),
                arguments_json: r#"{"path":"a"}"#.to_owned(),
            }],
        };
        let json = serde_json::to_string(&message).expect("serializes");
        assert!(json.contains(r#""role":"assistant""#));
        let back: Message = serde_json::from_str(&json).expect("parses");
        assert_eq!(back, message);
    }

    #[test]
    fn only_done_is_terminal() {
        assert!(
            Event::Done {
                stop_reason: StopReason::EndTurn
            }
            .is_terminal()
        );
        assert!(!Event::TextDelta(String::new()).is_terminal());
        assert!(!Event::Usage(Usage::default()).is_terminal());
    }
}
