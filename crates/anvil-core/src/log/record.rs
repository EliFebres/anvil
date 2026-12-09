//! One line of a session log: who, when, and what happened.
//!
//! Every key is a plain English word, every value a word, a number, a
//! text, or one list or map of those, so a line nests at most two levels
//! and a person can read a log top to bottom. The order of the fields
//! here is the order of the keys in the file.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::agent::{Outcome, StuckDecision, StuckReason};
pub use crate::tools::sha256_hex;
use crate::tools::{Decision, TestsStatus};
use anvil_types::policy::Role;

/// A line without its own hash: what the hash is computed over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRecord {
    /// When it happened: local time with its offset from UTC, to the
    /// millisecond, such as `2026-12-01T14:03:22.418-05:00`.
    pub time: String,
    /// The line's position in the session, from 1.
    pub sequence: u64,
    /// The session id.
    pub session: String,
    /// The Windows user, from `USERNAME`.
    pub user: String,
    /// The machine, from `COMPUTERNAME`.
    pub host: String,
    /// What happened. Its name is the `event` key and its own fields
    /// follow it.
    #[serde(flatten)]
    pub event: LogEvent,
    /// The hash of the line before, or [`super::GENESIS`] on the first line.
    pub previous_hash: String,
}

/// What happened, with the fields of that event. The `event` key holds
/// the variant's name in snake case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LogEvent {
    /// A session started. Always the first line.
    SessionStart {
        /// The Anvil version.
        anvil_version: String,
        /// The commit Anvil was built from, or `unknown`.
        build_commit: String,
        /// SHA-256 of the running Anvil program, or `unknown`.
        binary_sha256: String,
        /// SHA-256 of the policy file in force.
        policy_sha256: String,
        /// What the policy allows, in plain sentences.
        policy_allows: String,
        /// The Windows account as `DOMAIN\user`, when Windows names a
        /// domain or machine for it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        windows_user: Option<String>,
        /// The project folder the session works in.
        project_folder: String,
        /// The Windows version as `ver` prints it, or `unknown`.
        windows_version: String,
        /// The `host:port` every model request goes to.
        model_endpoint: String,
        /// The model's name; with two models, each with its role.
        model: String,
    },
    /// The user sent a request, which starts a task.
    Request {
        /// The task's number in the session, from 1.
        task: u32,
        /// The request, in full.
        request: String,
    },
    /// The model wrote a plan that is put to the user.
    Plan {
        /// The model's reply that holds the plan, in full.
        plan: String,
        /// Every file the plan names, as `change: src/lib.rs`.
        files: Vec<String>,
        /// Every command the plan names.
        commands: Vec<String>,
    },
    /// The user answered the plan.
    PlanDecision {
        /// The answer.
        decision: PlanAnswer,
        /// What the user wrote when sending the plan back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
    },
    /// One tool call, written when it ended. A call that never ran
    /// because it was denied or refused is still one line.
    ToolCall {
        /// The tool the model named.
        tool: String,
        /// The model that made the call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// The arguments, in full: each argument's name and its value as
        /// text. Arguments that are not a JSON object are under `unparsed`.
        arguments: BTreeMap<String, String>,
        /// Why the call ran or did not run.
        decision: CallDecision,
        /// The policy key or built-in rule that refused the call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused_by: Option<String>,
        /// Whether the call succeeded.
        result: CallResult,
        /// How long the tool ran; 0 when it did not run.
        duration_milliseconds: u64,
        /// The exit code of the command, when one ran and exited.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// The first 2,000 characters of the command's output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        /// Every project file the command created, changed or deleted, as
        /// `created: out.txt (unplanned)`. A file the plan named has no
        /// marker; the others are `(unplanned)` or `(violation)`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files_changed_by_command: Option<Vec<String>>,
    },
    /// A file tool created, modified or deleted a file. Follows the
    /// `tool_call` line of the call that did it, which holds the exact
    /// text written.
    FileChange {
        /// The file, relative to the project folder.
        path: String,
        /// What happened to it.
        change: FileChangeKind,
        /// Lines the call added.
        lines_added: u64,
        /// Lines the call removed.
        lines_removed: u64,
        /// The changed line ranges in the new file's numbering, such as
        /// `12-18` or `40`; for a deletion, the old file's whole range.
        changed_lines: Vec<String>,
        /// SHA-256 of the file before, or `null` when it did not exist.
        sha256_before: Option<String>,
        /// SHA-256 of the file after, or `null` when it was deleted.
        sha256_after: Option<String>,
    },
    /// One request to the model finished.
    ModelRequest {
        /// The model or deployment that answered.
        model: String,
        /// Whether that model is the policy's planner or its executor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<Role>,
        /// Tokens sent.
        input_tokens: u64,
        /// Tokens received.
        output_tokens: u64,
        /// How long the request took.
        duration_milliseconds: u64,
        /// Secrets redacted from what entered the conversation since the
        /// previous model request.
        redactions: u64,
    },
    /// Anvil refused something that is not a tool call.
    Refusal {
        /// What was refused.
        refused: String,
        /// Why.
        reason: String,
    },
    /// The build was stuck, the task paused, and a person chose what
    /// happens next. No model takes over a step without this line.
    Escalation {
        /// Why the task paused.
        reason: StuckReason,
        /// The open step of the plan, as the plan words it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<String>,
        /// The first line of the last failure.
        last_failure: String,
        /// What the person chose.
        decision: StuckDecision,
        /// The model that has the build after the answer.
        model: String,
    },
    /// The user took back what a task changed.
    Undo {
        /// The number of the task that was undone.
        task: u32,
        /// The first line of that task's request.
        request: String,
        /// What happened to each file, as `restored: src/lib.rs`.
        files: Vec<String>,
    },
    /// A task ended.
    TaskEnd {
        /// The task's number in the session, from 1.
        task: u32,
        /// How it ended.
        outcome: Outcome,
        /// Why it did not complete.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// Whether the project's tests ran, and the result of the last run.
        tests: TestsStatus,
        /// Every file the file tools changed, as `src/lib.rs (+3 -1)`.
        files_changed: Vec<String>,
        /// How often each tool was called.
        tools_used: BTreeMap<String, u32>,
        /// Tokens the task counted against the session's limit.
        tokens: u64,
        /// How long the task took.
        duration_milliseconds: u64,
    },
    /// The session ended. Always the last line of a session that could
    /// still write its log.
    SessionEnd {
        /// Why it ended.
        reason: EndReason,
        /// The error's text, when the reason is `error` or `log_failed`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// How many tasks the session ran.
        tasks: u32,
    },
}

/// What the user said about a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanAnswer {
    /// Build it.
    Approved,
    /// Plan again, with the user's feedback.
    SentBack,
    /// Do not build it; the task ends.
    Rejected,
}

/// Why a tool call ran or did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallDecision {
    /// The tool only reads, so nobody is asked.
    AllowedByPolicy,
    /// The approved plan named the file or the exact command, and the
    /// policy lets a plan cover what it named.
    CoveredByPlan,
    /// The user said yes to this one call.
    ApprovedByUser,
    /// The user approved this file or this exact command for the rest of
    /// the task, now or earlier in it.
    ApprovedForTask,
    /// The user said no. The call did not run.
    DeniedByUser,
    /// A rule refused the call before anyone was asked. The call did not
    /// run, and `refused_by` names the rule.
    RefusedByPolicy,
    /// The call reached no decision and did not run: no tool has that
    /// name, the arguments were not JSON, or the task was being stopped.
    NotDecided,
}

impl From<Option<Decision>> for CallDecision {
    fn from(decision: Option<Decision>) -> Self {
        match decision {
            Some(Decision::AllowedByPolicy) => Self::AllowedByPolicy,
            Some(Decision::CoveredByPlan) => Self::CoveredByPlan,
            Some(Decision::ApprovedByUser) => Self::ApprovedByUser,
            Some(Decision::ApprovedForTask) => Self::ApprovedForTask,
            Some(Decision::DeniedByUser) => Self::DeniedByUser,
            Some(Decision::RefusedByPolicy { .. }) => Self::RefusedByPolicy,
            None => Self::NotDecided,
        }
    }
}

/// Whether a tool call succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallResult {
    /// The tool ran and reported success.
    Ok,
    /// The tool failed, or the call did not run.
    Error,
}

/// What a file tool did to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeKind {
    /// The file did not exist before.
    Created,
    /// The file existed and has new contents.
    Modified,
    /// The file no longer exists.
    Deleted,
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    /// The user left.
    UserQuit,
    /// A line could not be written, so the session stopped. A log that
    /// failed for good cannot take this line either and ends without it.
    LogFailed,
    /// Anvil stopped on an error.
    Error,
    /// The session used the tokens the policy's `[limits] session_tokens`
    /// gives it.
    TokenLimit,
}

impl LogEvent {
    /// The value of the line's `event` key.
    ///
    /// # Returns
    ///
    /// Such as `tool_call`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::SessionStart { .. } => "session_start",
            Self::Request { .. } => "request",
            Self::Plan { .. } => "plan",
            Self::PlanDecision { .. } => "plan_decision",
            Self::ToolCall { .. } => "tool_call",
            Self::FileChange { .. } => "file_change",
            Self::ModelRequest { .. } => "model_request",
            Self::Refusal { .. } => "refusal",
            Self::Escalation { .. } => "escalation",
            Self::Undo { .. } => "undo",
            Self::TaskEnd { .. } => "task_end",
            Self::SessionEnd { .. } => "session_end",
        }
    }

    /// The event with every text in it passed through `scrub`.
    ///
    /// Every variant is taken apart without `..`, so a field added later
    /// does not compile until it is handled here: no text reaches a log
    /// without passing the redactor.
    ///
    /// # Arguments
    ///
    /// * `scrub` - Replaces the secrets in one text.
    ///
    /// # Returns
    ///
    /// The event to write.
    pub fn redacted(self, scrub: &dyn Fn(&str) -> String) -> Self {
        let text = |value: String| scrub(&value);
        let optional = |value: Option<String>| value.map(|value| scrub(&value));
        let list = |values: Vec<String>| values.iter().map(|value| scrub(value)).collect();
        match self {
            Self::SessionStart {
                anvil_version,
                build_commit,
                binary_sha256,
                policy_sha256,
                policy_allows,
                windows_user,
                project_folder,
                windows_version,
                model_endpoint,
                model,
            } => Self::SessionStart {
                anvil_version: text(anvil_version),
                build_commit: text(build_commit),
                binary_sha256: text(binary_sha256),
                policy_sha256: text(policy_sha256),
                policy_allows: text(policy_allows),
                windows_user: optional(windows_user),
                project_folder: text(project_folder),
                windows_version: text(windows_version),
                model_endpoint: text(model_endpoint),
                model: text(model),
            },
            Self::Request { task, request } => Self::Request {
                task,
                request: text(request),
            },
            Self::Plan {
                plan,
                files,
                commands,
            } => Self::Plan {
                plan: text(plan),
                files: list(files),
                commands: list(commands),
            },
            Self::PlanDecision { decision, feedback } => Self::PlanDecision {
                decision,
                feedback: optional(feedback),
            },
            Self::ToolCall {
                tool,
                model,
                arguments,
                decision,
                refused_by,
                result,
                duration_milliseconds,
                exit_code,
                output,
                files_changed_by_command,
            } => Self::ToolCall {
                tool: text(tool),
                model: optional(model),
                arguments: arguments
                    .iter()
                    .map(|(name, value)| (scrub(name), scrub(value)))
                    .collect(),
                decision,
                refused_by: optional(refused_by),
                result,
                duration_milliseconds,
                exit_code,
                output: optional(output),
                files_changed_by_command: files_changed_by_command.map(list),
            },
            Self::FileChange {
                path,
                change,
                lines_added,
                lines_removed,
                changed_lines,
                sha256_before,
                sha256_after,
            } => Self::FileChange {
                path: text(path),
                change,
                lines_added,
                lines_removed,
                changed_lines: list(changed_lines),
                sha256_before: optional(sha256_before),
                sha256_after: optional(sha256_after),
            },
            Self::ModelRequest {
                model,
                role,
                input_tokens,
                output_tokens,
                duration_milliseconds,
                redactions,
            } => Self::ModelRequest {
                model: text(model),
                role,
                input_tokens,
                output_tokens,
                duration_milliseconds,
                redactions,
            },
            Self::Refusal { refused, reason } => Self::Refusal {
                refused: text(refused),
                reason: text(reason),
            },
            Self::Escalation {
                reason,
                step,
                last_failure,
                decision,
                model,
            } => Self::Escalation {
                reason,
                step: step.map(text),
                last_failure: text(last_failure),
                decision,
                model: text(model),
            },
            Self::Undo {
                task,
                request,
                files,
            } => Self::Undo {
                task,
                request: text(request),
                files: list(files),
            },
            Self::TaskEnd {
                task,
                outcome,
                detail,
                tests,
                files_changed,
                tools_used,
                tokens,
                duration_milliseconds,
            } => Self::TaskEnd {
                task,
                outcome,
                detail: optional(detail),
                tests,
                files_changed: list(files_changed),
                tools_used: tools_used
                    .iter()
                    .map(|(tool, count)| (scrub(tool), *count))
                    .collect(),
                tokens,
                duration_milliseconds,
            },
            Self::SessionEnd {
                reason,
                error,
                tasks,
            } => Self::SessionEnd {
                reason,
                error: optional(error),
                tasks,
            },
        }
    }
}

/// The key a `tool_call` line files arguments under when they are not a
/// JSON object with distinct names.
pub const UNPARSED: &str = "unparsed";

/// A tool call's arguments, each by name with its value as text, so a
/// line stays two levels deep whatever the model sent: a text value as
/// the text it stands for, any other value as the JSON the model wrote
/// (`1e3` stays `1e3`). Arguments that are not a JSON object, or that
/// give one name twice, are kept whole under [`UNPARSED`]: a tool reads
/// the last value of a repeated name, and the log must hold both.
///
/// # Arguments
///
/// * `arguments_json` - The arguments as the model sent them.
///
/// # Returns
///
/// Each argument's name and its value as text.
pub fn arguments_as_sent(arguments_json: &str) -> BTreeMap<String, String> {
    let unparsed = || BTreeMap::from([(UNPARSED.to_owned(), arguments_json.to_owned())]);
    let Ok(sent) = serde_json::from_str::<ArgumentsAsSent>(arguments_json) else {
        return unparsed();
    };
    let mut arguments = BTreeMap::new();
    for (name, raw) in sent.0 {
        let value =
            serde_json::from_str::<String>(raw.get()).unwrap_or_else(|_| raw.get().to_owned());
        if arguments.insert(name, value).is_some() {
            return unparsed();
        }
    }
    arguments
}

/// The members of a JSON object in the order and the spelling they were
/// sent in, repeated names included.
struct ArgumentsAsSent(Vec<(String, Box<serde_json::value::RawValue>)>);

impl<'de> Deserialize<'de> for ArgumentsAsSent {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        /// Collects the members of one object.
        struct Members;

        impl<'de> serde::de::Visitor<'de> for Members {
            type Value = ArgumentsAsSent;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(ArgumentsAsSent(members))
            }
        }

        deserializer.deserialize_map(Members)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_is_written_with_its_name_first_and_its_fields_in_order() {
        let event = LogEvent::PlanDecision {
            decision: PlanAnswer::SentBack,
            feedback: Some("smaller steps".to_owned()),
        };
        assert_eq!(
            serde_json::to_string(&event).expect("json"),
            r#"{"event":"plan_decision","decision":"sent_back","feedback":"smaller steps"}"#
        );
        assert_eq!(event.name(), "plan_decision");
    }

    #[test]
    fn a_field_that_does_not_apply_is_left_out_and_a_missing_digest_is_null() {
        let approved = LogEvent::PlanDecision {
            decision: PlanAnswer::Approved,
            feedback: None,
        };
        assert_eq!(
            serde_json::to_string(&approved).expect("json"),
            r#"{"event":"plan_decision","decision":"approved"}"#
        );
        let created = LogEvent::FileChange {
            path: "a.txt".to_owned(),
            change: FileChangeKind::Created,
            lines_added: 1,
            lines_removed: 0,
            changed_lines: vec!["1".to_owned()],
            sha256_before: None,
            sha256_after: Some("ab".to_owned()),
        };
        let json = serde_json::to_string(&created).expect("json");
        assert!(
            json.contains(r#""sha256_before":null,"sha256_after":"ab""#),
            "{json}"
        );
    }

    #[test]
    fn every_decision_of_the_registry_has_its_word() {
        let words = |decision: Option<Decision>| {
            serde_json::to_string(&CallDecision::from(decision)).expect("json")
        };
        for decision in [
            Decision::AllowedByPolicy,
            Decision::CoveredByPlan,
            Decision::ApprovedByUser,
            Decision::ApprovedForTask,
            Decision::DeniedByUser,
            Decision::RefusedByPolicy { key: "shell.allow" },
        ] {
            assert_eq!(words(Some(decision)), format!("\"{}\"", decision.as_str()));
        }
        assert_eq!(words(None), "\"not_decided\"");
    }

    #[test]
    fn a_line_from_before_the_newer_fields_reads_and_writes_back_byte_for_byte() {
        // Lines as 0.2.1 wrote them: no `windows_user`, `role` or the
        // `model` of a tool call. A hash chain over them must still verify.
        for line in [
            r#"{"event":"session_start","anvil_version":"0.2.1","build_commit":"unknown","binary_sha256":"unknown","policy_sha256":"p","policy_allows":"a","project_folder":"C:/src","windows_version":"w","model_endpoint":"h:443","model":"m"}"#,
            r#"{"event":"model_request","model":"m","input_tokens":1,"output_tokens":2,"duration_milliseconds":3,"redactions":0}"#,
            r#"{"event":"tool_call","tool":"read_file","arguments":{"path":"a"},"decision":"allowed_by_policy","result":"ok","duration_milliseconds":1}"#,
        ] {
            let event: LogEvent = serde_json::from_str(line).expect("an older line reads");
            assert_eq!(serde_json::to_string(&event).expect("json"), line);
        }
    }

    #[test]
    fn redaction_reaches_every_text_of_every_event() {
        let secret = "SECRET";
        let s = || secret.to_owned();
        let events = vec![
            LogEvent::SessionStart {
                windows_user: Some(s()),
                anvil_version: s(),
                build_commit: s(),
                binary_sha256: s(),
                policy_sha256: s(),
                policy_allows: s(),
                project_folder: s(),
                windows_version: s(),
                model_endpoint: s(),
                model: s(),
            },
            LogEvent::Request {
                task: 1,
                request: s(),
            },
            LogEvent::Plan {
                plan: s(),
                files: vec![s()],
                commands: vec![s()],
            },
            LogEvent::PlanDecision {
                decision: PlanAnswer::SentBack,
                feedback: Some(s()),
            },
            LogEvent::ToolCall {
                model: Some(s()),
                tool: s(),
                arguments: BTreeMap::from([(s(), s())]),
                decision: CallDecision::RefusedByPolicy,
                refused_by: Some(s()),
                result: CallResult::Error,
                duration_milliseconds: 1,
                exit_code: Some(1),
                output: Some(s()),
                files_changed_by_command: Some(vec![s()]),
            },
            LogEvent::FileChange {
                path: s(),
                change: FileChangeKind::Modified,
                lines_added: 1,
                lines_removed: 1,
                changed_lines: vec![s()],
                sha256_before: Some(s()),
                sha256_after: Some(s()),
            },
            LogEvent::ModelRequest {
                role: Some(Role::Planner),
                model: s(),
                input_tokens: 1,
                output_tokens: 1,
                duration_milliseconds: 1,
                redactions: 0,
            },
            LogEvent::Refusal {
                refused: s(),
                reason: s(),
            },
            LogEvent::Escalation {
                reason: StuckReason::ToolCalls,
                step: Some(s()),
                last_failure: s(),
                decision: StuckDecision::Stop,
                model: s(),
            },
            LogEvent::Undo {
                task: 1,
                request: s(),
                files: vec![s()],
            },
            LogEvent::TaskEnd {
                task: 1,
                outcome: Outcome::Failed,
                detail: Some(s()),
                tests: TestsStatus::Failed,
                files_changed: vec![s()],
                tools_used: BTreeMap::from([(s(), 1)]),
                tokens: 1,
                duration_milliseconds: 1,
            },
            LogEvent::SessionEnd {
                reason: EndReason::Error,
                error: Some(s()),
                tasks: 1,
            },
        ];
        assert_eq!(events.len(), 12, "one of every event");
        for event in events {
            let name = event.name();
            let before = serde_json::to_string(&event).expect("json");
            assert!(before.contains(secret), "{name} holds a text");
            let after = event.redacted(&|text| text.replace(secret, "[REDACTED]"));
            let json = serde_json::to_string(&after).expect("json");
            assert!(!json.contains(secret), "{name}: {json}");
            assert_eq!(after.name(), name);
        }
    }
}
