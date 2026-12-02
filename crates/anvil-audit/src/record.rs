//! One usage record and the rules that keep content out of it.
//!
//! The CLI builds a [`RecordKind`] from each loop event. Everything that
//! could carry project or model text goes through a constructor here that
//! reduces it to a size, a digest, a class or a scrubbed line; the raw
//! strings never reach the file.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A stable 64-bit FNV-1a digest. Identical to anvil-core's, so digests of
/// tool arguments made here match digests of tool results made there.
///
/// # Arguments
///
/// * `bytes` - What to digest.
///
/// # Returns
///
/// The digest.
pub fn digest(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    bytes.iter().fold(OFFSET, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
    })
}

/// Formats a digest as 16 lowercase hex digits.
///
/// # Arguments
///
/// * `digest` - The digest.
///
/// # Returns
///
/// The hex text.
pub fn hex(digest: u64) -> String {
    format!("{digest:016x}")
}

/// Tokens one completion used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Tokens {
    /// Uncached prompt tokens.
    pub input: u64,
    /// Output tokens.
    pub output: u64,
    /// Cached prompt tokens.
    pub cached: u64,
}

/// How a session was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    /// `anvil run`.
    Run,
}

/// Why a completion stopped, with provider-specific reasons collapsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopKind {
    /// The model finished its reply.
    EndTurn,
    /// The model asked for tools.
    ToolUse,
    /// The output cap was hit.
    MaxTokens,
    /// Anything else.
    Other,
}

/// How a tool call ended. Mirrors anvil-core's outcome names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcomeKind {
    /// Ran and succeeded.
    Completed,
    /// Ran and reported an error.
    Failed,
    /// A permission rule denied it.
    DeniedByRule,
    /// The user said no.
    DeclinedByUser,
    /// A hook or a built-in block list stopped it.
    Blocked,
    /// No tool has that name.
    UnknownTool,
    /// The arguments were not valid JSON.
    InvalidArguments,
}

impl ToolOutcomeKind {
    /// The snake_case name, as it appears in the file.
    ///
    /// # Returns
    ///
    /// The name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::DeniedByRule => "denied_by_rule",
            Self::DeclinedByUser => "declined_by_user",
            Self::Blocked => "blocked",
            Self::UnknownTool => "unknown_tool",
            Self::InvalidArguments => "invalid_arguments",
        }
    }
}

/// What the user answered to a permission prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionAnswer {
    /// Allowed once.
    Yes,
    /// Declined.
    No,
    /// Allowed for the rest of the session, kept in memory.
    Session,
}

/// The scope a permission decision ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    /// Allowed for one call, at a prompt.
    Once,
    /// Allowed for the rest of the session: a session answer or a session
    /// approval given earlier.
    Session,
    /// Allowed by a permission rule.
    Rule,
    /// Refused, by the user or by a `deny` rule.
    Deny,
    /// Refused by the blocked list.
    Blocked,
}

/// A warning's class; the message itself is never recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarningClass {
    /// Compaction failed and the loop continued uncompacted.
    CompactionFailed,
    /// A hook misbehaved.
    Hook,
    /// Anything else.
    Other,
}

impl WarningClass {
    /// Classifies a warning by its leading words.
    ///
    /// # Arguments
    ///
    /// * `message` - The warning text.
    ///
    /// # Returns
    ///
    /// The class.
    pub fn of(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        if lower.starts_with("compaction") {
            Self::CompactionFailed
        } else if lower.contains("hook") {
            Self::Hook
        } else {
            Self::Other
        }
    }
}

/// Why a session's memory summarizer did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySkipReason {
    /// The session finished and changed few lines.
    UneventfulSmallDiff,
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SessionOutcome {
    /// The loop reached Done.
    Done,
    /// The loop stopped early.
    Incomplete {
        /// The reason's tag, such as `turn_budget`.
        reason: String,
    },
    /// The loop stopped early after a tool call was denied.
    Denied {
        /// The reason's tag.
        reason: String,
    },
    /// The provider failed.
    ProviderError {
        /// The error's tag, such as `http` or `timeout`.
        kind: String,
    },
}

impl SessionOutcome {
    /// The failure class, such as
    /// `incomplete:turn_budget`.
    ///
    /// # Returns
    ///
    /// The class.
    pub fn class(&self) -> String {
        match self {
            Self::Done => "done".to_owned(),
            Self::Incomplete { reason } => format!("incomplete:{reason}"),
            Self::Denied { reason } => format!("denied:{reason}"),
            Self::ProviderError { kind } => format!("provider_error:{kind}"),
        }
    }
}

/// What happened, without the content it happened to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RecordKind {
    /// A session began.
    SessionStarted {
        /// How.
        mode: SessionMode,
    },
    /// The loop entered a state.
    StateEntered {
        /// The state name.
        state: String,
        /// How many times this state has been entered, starting at 1.
        visit: u32,
    },
    /// One model completion ended.
    Turn {
        /// The state it ran in.
        state: String,
        /// The role whose provider served it (`planner`, `coder`,
        /// `summarizer`); absent in records written before roles were recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        /// The provider name from config.
        provider: String,
        /// The model name from config.
        model: String,
        /// Tokens used.
        tokens: Tokens,
        /// Wall-clock milliseconds.
        latency_ms: u64,
        /// Retries before the request got through.
        retries: u32,
        /// Why the model stopped.
        stop_reason: StopKind,
    },
    /// The model asked for a tool.
    ToolCall {
        /// The tool name.
        name: String,
        /// Byte length of the arguments JSON.
        args_bytes: usize,
        /// Digest of the arguments JSON.
        args_digest: String,
    },
    /// A tool call finished.
    ToolResult {
        /// The tool name.
        name: String,
        /// How it ended.
        outcome: ToolOutcomeKind,
        /// A class for grouping failures; `None` when it completed.
        error_class: Option<String>,
        /// Byte length of the full result.
        bytes: usize,
        /// Whether the model saw a truncated copy.
        truncated: bool,
        /// Digest of the full result.
        digest: String,
    },
    /// The user answered a permission prompt.
    Permission {
        /// The tool name.
        tool: String,
        /// The answer.
        answer: PermissionAnswer,
    },
    /// A permission decision: a prompt answer, or a standing approval, rule
    /// or block that decided without one. It holds no path, command, rule
    /// or argument, so a re-prompt after a session approval shows up as a
    /// prompted decision where a `covered` one was expected.
    PermissionDecision {
        /// The tool name.
        tool: String,
        /// The scope the decision ended with.
        scope: PermissionScope,
        /// Whether the call was decided without a prompt.
        covered: bool,
    },
    /// Older turns were replaced by a summary.
    Compacted {
        /// Messages the summary replaced.
        dropped: usize,
        /// The summarizer's provider name.
        provider: String,
        /// The summarizer's model name.
        model: String,
        /// Tokens the summarizer used, when reported.
        tokens: Option<Tokens>,
    },
    /// The provider failed.
    ProviderError {
        /// The provider name from config.
        provider: String,
        /// The error's tag.
        kind: String,
        /// The HTTP status, when there was one.
        http_status: Option<u16>,
    },
    /// The loop warned.
    Warning {
        /// The class.
        class: WarningClass,
    },
    /// A skill requires a tool that is not registered.
    SkillRequires {
        /// The skill name.
        skill: String,
        /// The missing tool.
        tool: String,
    },
    /// The end-of-session memory summarizer was skipped.
    MemorySkipped {
        /// Why.
        reason: MemorySkipReason,
    },
    /// The session ended.
    SessionEnded {
        /// How.
        #[serde(flatten)]
        outcome: SessionOutcome,
    },
}

impl RecordKind {
    /// A tool call record from the arguments JSON.
    ///
    /// # Arguments
    ///
    /// * `name` - The tool name.
    /// * `arguments_json` - The arguments; digested, not stored.
    ///
    /// # Returns
    ///
    /// The record.
    pub fn tool_call(name: &str, arguments_json: &str) -> Self {
        Self::ToolCall {
            name: name.to_owned(),
            args_bytes: arguments_json.len(),
            args_digest: hex(digest(arguments_json.as_bytes())),
        }
    }

    /// A tool result record.
    ///
    /// The error class lets the classifier group repeats of one failure. For
    /// a tool that ran and failed it digests the first line of the result
    /// with case and digits removed; for shell commands that line is usually
    /// program output, so shell failures rarely share a class. Every other
    /// outcome is its own class.
    ///
    /// # Arguments
    ///
    /// * `name` - The tool name.
    /// * `outcome` - How it ended.
    /// * `preview` - The first line of the result; digested, not stored.
    /// * `bytes` - Byte length of the full result.
    /// * `truncated` - Whether the model saw a truncated copy.
    /// * `digest` - Digest of the full result.
    ///
    /// # Returns
    ///
    /// The record.
    pub fn tool_result(
        name: &str,
        outcome: ToolOutcomeKind,
        preview: &str,
        bytes: usize,
        truncated: bool,
        digest: u64,
    ) -> Self {
        let error_class = match outcome {
            ToolOutcomeKind::Completed => None,
            ToolOutcomeKind::Failed => {
                let normalized: String = preview
                    .to_lowercase()
                    .chars()
                    .filter(|c| !c.is_ascii_digit())
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let class = hex(self::digest(normalized.as_bytes()));
                Some(format!("failed:{}", &class[..8]))
            }
            other => Some(other.name().to_owned()),
        };
        Self::ToolResult {
            name: name.to_owned(),
            outcome,
            error_class,
            bytes,
            truncated,
            digest: hex(digest),
        }
    }

    /// The tag written to the file, such as `tool_result`.
    ///
    /// # Returns
    ///
    /// The tag.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::SessionStarted { .. } => "session_started",
            Self::StateEntered { .. } => "state_entered",
            Self::Turn { .. } => "turn",
            Self::ToolCall { .. } => "tool_call",
            Self::ToolResult { .. } => "tool_result",
            Self::Permission { .. } => "permission",
            Self::PermissionDecision { .. } => "permission_decision",
            Self::Compacted { .. } => "compacted",
            Self::ProviderError { .. } => "provider_error",
            Self::Warning { .. } => "warning",
            Self::SkillRequires { .. } => "skill_requires",
            Self::MemorySkipped { .. } => "memory_skipped",
            Self::SessionEnded { .. } => "session_ended",
        }
    }
}

/// One line of a usage file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// When it happened.
    pub ts: DateTime<Utc>,
    /// The session id, a ULID.
    pub session: String,
    /// Digest of the project path, so the home copy can tell projects apart
    /// without naming them.
    pub project: String,
    /// What happened.
    #[serde(flatten)]
    pub kind: RecordKind,
}

impl Record {
    /// A record stamped with the current time.
    ///
    /// # Arguments
    ///
    /// * `session` - The session id.
    /// * `project` - The project digest.
    /// * `kind` - What happened.
    ///
    /// # Returns
    ///
    /// The record.
    pub fn now(session: &str, project: &str, kind: RecordKind) -> Self {
        Self {
            ts: Utc::now(),
            session: session.to_owned(),
            project: project.to_owned(),
            kind,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_matches_anvil_core_vectors() {
        assert_eq!(digest(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(digest(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(hex(0xaf63_dc4c_8601_ec8c), "af63dc4c8601ec8c");
    }

    #[test]
    fn a_turn_without_a_role_still_parses_and_one_with_a_role_keeps_it() {
        let old = r#"{"ts":"2026-10-30T10:00:00Z","session":"s","project":"p","event":"turn","state":"build","provider":"fast","model":"m1","tokens":{"input":1,"output":2,"cached":0},"latency_ms":5,"retries":0,"stop_reason":"end_turn"}"#;
        let record: Record = serde_json::from_str(old).expect("an old line parses");
        assert!(matches!(record.kind, RecordKind::Turn { role: None, .. }));
        assert!(
            !serde_json::to_string(&record)
                .expect("json")
                .contains("role")
        );

        let new = old.replace(r#""state":"build""#, r#""state":"plan","role":"planner""#);
        let record: Record = serde_json::from_str(&new).expect("a new line parses");
        assert!(
            matches!(&record.kind, RecordKind::Turn { role: Some(role), .. } if role == "planner")
        );
    }

    #[test]
    fn tool_call_keeps_size_and_digest_only() {
        let record = RecordKind::tool_call("write_file", r#"{"path":"secret.rs"}"#);
        let json = serde_json::to_string(&record).expect("json");
        assert!(!json.contains("secret"));
        assert!(json.contains(r#""event":"tool_call""#));
        assert!(json.contains(r#""args_bytes":20"#));
    }

    #[test]
    fn error_class_groups_failures_without_digits() {
        let a = RecordKind::tool_result("shell", ToolOutcomeKind::Failed, "error 12", 5, false, 1);
        let b = RecordKind::tool_result("shell", ToolOutcomeKind::Failed, "ERROR 99", 5, false, 2);
        let c = RecordKind::tool_result("shell", ToolOutcomeKind::Failed, "other", 5, false, 3);
        let class = |record: &RecordKind| match record {
            RecordKind::ToolResult { error_class, .. } => error_class.clone(),
            _ => None,
        };
        assert_eq!(class(&a), class(&b));
        assert_ne!(class(&a), class(&c));
        assert!(class(&a).expect("class").starts_with("failed:"));
        assert!(
            !serde_json::to_string(&a)
                .expect("json")
                .contains("error 12")
        );
        let unknown =
            RecordKind::tool_result("nope", ToolOutcomeKind::UnknownTool, "x", 1, false, 0);
        assert_eq!(class(&unknown).as_deref(), Some("unknown_tool"));
        let ok = RecordKind::tool_result("glob", ToolOutcomeKind::Completed, "x", 1, false, 0);
        assert_eq!(class(&ok), None);
    }

    #[test]
    fn permission_decision_serializes_tool_scope_and_coverage_only() {
        let record = RecordKind::PermissionDecision {
            tool: "edit_file".to_owned(),
            scope: PermissionScope::Session,
            covered: true,
        };
        let json = serde_json::to_value(&record).expect("json");
        let mut fields: Vec<&str> = json
            .as_object()
            .map(|object| object.keys().map(String::as_str).collect())
            .unwrap_or_default();
        fields.sort_unstable();
        assert_eq!(fields, vec!["covered", "event", "scope", "tool"], "{json}");
        assert_eq!(json["event"], "permission_decision");
        assert_eq!(record.tag(), "permission_decision");
        let back: RecordKind = serde_json::from_value(json).expect("round trip");
        assert_eq!(back, record);
        for (scope, text) in [
            (PermissionScope::Once, "once"),
            (PermissionScope::Rule, "rule"),
            (PermissionScope::Deny, "deny"),
            (PermissionScope::Blocked, "blocked"),
        ] {
            assert_eq!(serde_json::to_value(scope).expect("json"), text);
        }
    }

    #[test]
    fn memory_skipped_is_a_fixed_tag() {
        let record = Record::now(
            "s",
            "p",
            RecordKind::MemorySkipped {
                reason: MemorySkipReason::UneventfulSmallDiff,
            },
        );
        assert_eq!(record.kind.tag(), "memory_skipped");
        let json = serde_json::to_string(&record).expect("json");
        assert!(
            json.contains(r#""event":"memory_skipped","reason":"uneventful_small_diff""#),
            "{json}"
        );
        let back: Record = serde_json::from_str(&json).expect("parses");
        assert_eq!(back, record);
    }

    #[test]
    fn warnings_are_classified_by_prefix() {
        assert_eq!(
            WarningClass::of("compaction failed; continuing uncompacted: boom"),
            WarningClass::CompactionFailed
        );
        assert_eq!(
            WarningClass::of("a PreToolUse hook timed out"),
            WarningClass::Hook
        );
        assert_eq!(WarningClass::of("something odd"), WarningClass::Other);
    }

    #[test]
    fn session_outcome_round_trips_and_classes() {
        let record = Record::now(
            "s",
            "p",
            RecordKind::SessionEnded {
                outcome: SessionOutcome::Incomplete {
                    reason: "turn_budget".to_owned(),
                },
            },
        );
        let json = serde_json::to_string(&record).expect("json");
        assert!(json.contains(r#""event":"session_ended""#));
        assert!(json.contains(r#""outcome":"incomplete""#));
        let back: Record = serde_json::from_str(&json).expect("parses");
        assert_eq!(back, record);
        let RecordKind::SessionEnded { outcome } = back.kind else {
            panic!("ended");
        };
        assert_eq!(outcome.class(), "incomplete:turn_budget");
        assert_eq!(SessionOutcome::Done.class(), "done");
    }
}
