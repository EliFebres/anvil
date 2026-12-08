//! The session log of `anvil run`: what the loop did, as one line for
//! each event in one file under the policy's `[logs] dir`.
//!
//! Everything here translates loop events into log events and decides
//! when to stop; the line, its canonical form, the chain and the redaction
//! of every text live in `anvil_core::log`. The log is always required: a
//! session does not start when its file cannot be created, and stops at
//! the first write that fails.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use anvil_core::agent::{LoopEvent, PlanDecision, ViolationDecision};
use anvil_core::guard::DataGuard;
use anvil_core::log::{
    CallDecision, CallResult, EndReason, FileChangeKind, LogEvent, PlanAnswer, SessionLog,
    arguments_as_sent as arguments_of, session_log_path,
};
use anvil_core::provider::Usage;
use anvil_core::tools::shell::SHELL_TOOL_NAME;
use anvil_core::tools::{CallGate, CommandChange, Decision, Marker, ToolOutcome, UndoReport};
use anvil_types::policy::{Role, Targets};
use anyhow::bail;
use sha2::Digest as _;
use tokio::sync::watch;

use crate::wiring::Wiring;

/// How many characters of a command's output a `tool_call` line keeps.
const OUTPUT_CHARACTERS: usize = 2000;

/// Writes one session's log and stops the session when it cannot.
pub struct Recorder {
    /// The log.
    log: SessionLog,
    /// Where the log is written, for messages.
    path: PathBuf,
    /// Counts what was redacted from the conversation.
    guard: DataGuard,
    /// The model's name, for `model_request` lines.
    model: String,
    /// The guard's count at the previous model request.
    redactions_seen: AtomicU64,
    /// How many tasks the session has started.
    tasks: AtomicU32,
    /// Set to the reason once a write fails; the session stops.
    stop: watch::Sender<Option<String>>,
    /// Set once the session reached its token limit, with the numbers.
    token_limit: OnceLock<String>,
}

impl Recorder {
    /// Creates the session's log file before anything else happens in it.
    ///
    /// # Arguments
    ///
    /// * `wiring` - The session's wiring: policy and guard.
    /// * `session` - The session id.
    /// * `started` - When the session started, in local time; it names
    ///   the day folder and the file.
    ///
    /// # Returns
    ///
    /// The recorder, writing to
    /// `<logs dir>\<date>\<time>-<user>-<session>.jsonl`.
    ///
    /// # Errors
    ///
    /// When the file cannot be created. The session must not start then.
    pub fn open(
        wiring: &Wiring,
        session: &str,
        started: chrono::DateTime<chrono::Local>,
    ) -> anyhow::Result<Self> {
        let logs_dir = &wiring.policy.policy.logs.dir;
        let (user, host) = (env_or_unknown("USERNAME"), env_or_unknown("COMPUTERNAME"));
        let path = session_log_path(logs_dir, started, &user, session);
        match SessionLog::create(&path, session, &user, &host, wiring.guard.clone()) {
            Ok(log) => Ok(Self::over(wiring, log, path)),
            Err(error) => bail!(
                "the session does not start: its log cannot be created under the policy's [logs] dir: {error}. Ask an administrator to check that {} exists and that you may create files in it",
                logs_dir.display()
            ),
        }
    }

    /// A recorder over a log the caller built.
    fn over(wiring: &Wiring, log: SessionLog, path: PathBuf) -> Self {
        Self {
            log,
            path,
            guard: wiring.guard.clone(),
            model: models_text(&wiring.targets),
            redactions_seen: AtomicU64::new(wiring.guard.redaction_count()),
            tasks: AtomicU32::new(0),
            stop: watch::channel(None).0,
            token_limit: OnceLock::new(),
        }
    }

    /// A recorder over a log the caller built, for tests that make
    /// writes fail.
    #[cfg(test)]
    pub fn with_log(wiring: &Wiring, log: SessionLog) -> Self {
        Self::over(wiring, log, PathBuf::from("test-log"))
    }

    /// Where the log is written.
    ///
    /// # Returns
    ///
    /// The file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes the session's first line: this build, the policy in force
    /// and what it allows, the project, the machine and the model.
    ///
    /// # Arguments
    ///
    /// * `wiring` - The session's wiring.
    pub fn start(&self, wiring: &Wiring) {
        let policy = &wiring.policy;
        self.record(LogEvent::SessionStart {
            anvil_version: env!("CARGO_PKG_VERSION").to_owned(),
            build_commit: crate::cli::BUILD_COMMIT.unwrap_or("unknown").to_owned(),
            binary_sha256: binary_sha256().to_owned(),
            policy_sha256: policy.sha256.clone(),
            policy_allows: policy.policy.summary(),
            windows_user: windows_user(),
            project_folder: wiring.cwd.display().to_string(),
            windows_version: windows_version().to_owned(),
            model_endpoint: wiring.egress.allowed().to_owned(),
            model: self.model.clone(),
        });
    }

    /// Writes the line of a loop event, if it is one the log keeps.
    ///
    /// # Arguments
    ///
    /// * `event` - The event.
    pub fn event(&self, event: &LoopEvent) {
        if let LoopEvent::TaskStarted { .. } = event {
            self.tasks.fetch_add(1, Ordering::Relaxed);
        }
        let line = match event {
            LoopEvent::TurnFinished {
                model,
                role,
                usage,
                latency_ms,
                ..
            }
            | LoopEvent::Compacted {
                model,
                role,
                usage,
                latency_ms,
                ..
            } => Some(self.model_request(model, *role, *usage, *latency_ms)),
            other => line_of(other),
        };
        if let Some(line) = line {
            self.record(line);
        }
    }

    /// A `model_request` line, counting the secrets redacted since the
    /// previous one.
    fn model_request(
        &self,
        model: &str,
        role: Role,
        usage: Option<Usage>,
        duration_milliseconds: u64,
    ) -> LogEvent {
        let now = self.guard.redaction_count();
        let before = self.redactions_seen.swap(now, Ordering::Relaxed);
        let usage = usage.unwrap_or_default();
        LogEvent::ModelRequest {
            model: model.to_owned(),
            role: Some(role),
            input_tokens: usage.input.saturating_add(usage.cached),
            output_tokens: usage.output,
            duration_milliseconds,
            redactions: now.saturating_sub(before),
        }
    }

    /// Writes the session's last line.
    ///
    /// A session whose log failed tries too, so that a log which can be
    /// written again says why it ends; a log that failed for good ends
    /// without this line.
    ///
    /// # Arguments
    ///
    /// * `error` - What stopped the session, or `None` when the user left.
    pub fn end(&self, error: Option<&str>) {
        let failure = self.failure();
        let (reason, error) = match (&failure, error) {
            (Some(detail), _) => (EndReason::LogFailed, Some(detail.clone())),
            (None, Some(error)) => (EndReason::Error, Some(error.to_owned())),
            (None, None) => match self.token_limit.get() {
                Some(detail) => (EndReason::TokenLimit, Some(detail.clone())),
                None => (EndReason::UserQuit, None),
            },
        };
        let line = LogEvent::SessionEnd {
            reason,
            error,
            tasks: self.tasks.load(Ordering::Relaxed),
        };
        if failure.is_some() {
            // Nothing is left to stop when this write fails as well.
            let _ = self.log.append_last(line);
        } else {
            self.record(line);
        }
    }

    /// Notes that the session reached its token limit, so its last line
    /// says so.
    ///
    /// # Arguments
    ///
    /// * `detail` - The tokens used and the limit, in words.
    pub fn token_limit_reached(&self, detail: String) {
        // Only the first call can matter: the session ends after it.
        let _ = self.token_limit.set(detail);
    }

    /// Whether the session ended at its token limit.
    ///
    /// # Returns
    ///
    /// `true` once [`Recorder::token_limit_reached`] was called.
    pub fn at_token_limit(&self) -> bool {
        self.token_limit.get().is_some()
    }

    /// Why the log stopped the session, once it has.
    ///
    /// # Returns
    ///
    /// The first failed write, or `None`.
    pub fn failure(&self) -> Option<String> {
        self.stop.borrow().clone()
    }

    /// Resolves once a write fails; never otherwise.
    ///
    /// # Returns
    ///
    /// The reason.
    pub async fn stopped(&self) -> String {
        let mut watch = self.stop.subscribe();
        match watch.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone().unwrap_or_default(),
            Err(_) => std::future::pending().await,
        }
    }

    /// Appends one line. A failure stops the log and the session with it.
    fn record(&self, event: LogEvent) {
        if let Err(error) = self.log.append(event) {
            self.stop.send_if_modified(|reason| {
                let first = reason.is_none();
                if first {
                    *reason = Some(error.to_string());
                }
                first
            });
        }
    }
}

impl CallGate for Recorder {
    fn refusal(&self) -> Option<String> {
        self.failure()
            .map(|detail| format!("refused: the session log cannot be written ({detail})"))
    }
}

/// The log line of a loop event that needs nothing but the event itself.
///
/// # Arguments
///
/// * `event` - The event.
///
/// # Returns
///
/// The line, or `None` for an event the log does not keep (text as it
/// streams, state changes, what the UI draws) and for a model request,
/// which the recorder counts redactions for.
fn line_of(event: &LoopEvent) -> Option<LogEvent> {
    let line = match event {
        LoopEvent::TaskStarted { task, request } => LogEvent::Request {
            task: *task,
            request: request.clone(),
        },
        LoopEvent::PlanProposed { text, plan } => LogEvent::Plan {
            plan: text.clone(),
            files: plan
                .files
                .iter()
                .map(|file| format!("{}: {}", file.action.as_str(), file.path))
                .collect(),
            commands: plan
                .commands
                .iter()
                .map(|command| command.text.clone())
                .collect(),
        },
        LoopEvent::PlanReviewed { decision } => {
            let (decision, feedback) = match decision {
                PlanDecision::Approve => (PlanAnswer::Approved, None),
                PlanDecision::Revise(feedback) => (PlanAnswer::SentBack, Some(feedback.clone())),
                PlanDecision::Abort => (PlanAnswer::Rejected, None),
            };
            LogEvent::PlanDecision { decision, feedback }
        }
        LoopEvent::ToolFinished {
            name,
            model,
            arguments_json,
            outcome,
            decision,
            stats,
            text,
            is_error,
            duration_ms,
            command_changes,
            ..
        } => {
            // A command that started has an outcome of its own and a
            // decision that let it run.
            let ran_a_command = name == SHELL_TOOL_NAME
                && decision.is_some_and(Decision::allows)
                && matches!(outcome, ToolOutcome::Completed | ToolOutcome::Failed);
            LogEvent::ToolCall {
                tool: name.clone(),
                model: Some(model.clone()),
                arguments: arguments_of(arguments_json),
                decision: CallDecision::from(*decision),
                refused_by: decision.and_then(Decision::key).map(str::to_owned),
                result: if *is_error {
                    CallResult::Error
                } else {
                    CallResult::Ok
                },
                duration_milliseconds: *duration_ms,
                exit_code: stats.exit_code.filter(|_| ran_a_command),
                output: ran_a_command.then(|| text.chars().take(OUTPUT_CHARACTERS).collect()),
                files_changed_by_command: ran_a_command
                    .then(|| command_changes.iter().map(command_change).collect()),
            }
        }
        LoopEvent::FileChanged { change, .. } => LogEvent::FileChange {
            path: change.path.clone(),
            change: match (&change.before, &change.after) {
                (None, _) => FileChangeKind::Created,
                (Some(_), Some(_)) => FileChangeKind::Modified,
                (Some(_), None) => FileChangeKind::Deleted,
            },
            lines_added: count(change.added),
            lines_removed: count(change.removed),
            changed_lines: change.ranges.clone(),
            sha256_before: change.before.clone(),
            sha256_after: change.after.clone(),
        },
        LoopEvent::Refused { what, reason } => LogEvent::Refusal {
            refused: what.clone(),
            reason: reason.clone(),
        },
        LoopEvent::ViolationReviewed { changes, decision } => LogEvent::Refusal {
            refused:
                "the build, until the user answered: a command changed a file it must not touch"
                    .to_owned(),
            reason: format!(
                "{}; the user chose to {}",
                changes
                    .iter()
                    .map(command_change)
                    .collect::<Vec<_>>()
                    .join(", "),
                match decision {
                    ViolationDecision::Continue => "continue the task",
                    ViolationDecision::End => "end the task",
                }
            ),
        },
        LoopEvent::StuckReviewed {
            report,
            decision,
            model,
        } => LogEvent::Escalation {
            reason: report.reason,
            step: report.step.clone(),
            last_failure: report.last_failure.clone(),
            decision: *decision,
            model: model.clone(),
        },
        LoopEvent::Undone { report } => LogEvent::Undo {
            task: report.task,
            request: report.request.clone(),
            files: undone_files(report),
        },
        LoopEvent::TaskFinished { summary, .. } => LogEvent::TaskEnd {
            task: summary.task,
            outcome: summary.outcome,
            detail: summary.detail.clone(),
            tests: summary.tests,
            files_changed: summary
                .files
                .iter()
                .map(|file| format!("{} (+{} -{})", file.path, file.added, file.removed))
                .collect(),
            tools_used: summary.tools.clone(),
            tokens: summary.tokens,
            duration_milliseconds: u64::try_from(summary.duration.as_millis()).unwrap_or(u64::MAX),
        },
        _ => return None,
    };
    Some(line)
}

/// A line count as the log holds it.
fn count(lines: usize) -> u64 {
    u64::try_from(lines).unwrap_or(u64::MAX)
}

/// One file a command changed, as `created: out.txt (unplanned)`. A file
/// the plan named carries no marker.
fn command_change(change: &CommandChange) -> String {
    let marker = match change.marker {
        Marker::Planned => String::new(),
        Marker::Unplanned | Marker::Violation => format!(" ({})", change.marker.as_str()),
    };
    format!("{}: {}{marker}", change.kind.as_str(), change.path)
}

/// What an undo did to each file, one readable text per file.
fn undone_files(report: &UndoReport) -> Vec<String> {
    let listed = |word: &'static str, files: &[String]| -> Vec<String> {
        files.iter().map(|file| format!("{word}: {file}")).collect()
    };
    let mut files = listed("restored", &report.restored);
    files.extend(listed("deleted", &report.deleted));
    files.extend(listed("brought back", &report.brought_back));
    files.extend(listed(
        "left alone, changed since the task",
        &report.left_alone,
    ));
    files.extend(listed("could not be put back", &report.failed));
    files.extend(report.not_restored.iter().map(|change| {
        format!(
            "left alone, {} by a command: {}",
            change.kind.as_str(),
            change.path
        )
    }));
    files
}

/// The value of an environment variable, or `unknown` when it is not set
/// to anything.
///
/// The user and the machine come from the environment (`USERNAME` and
/// `COMPUTERNAME`), as Windows reports them to a process; a user who
/// controls the environment can change them.
fn env_or_unknown(name: &str) -> String {
    env_value(name).unwrap_or_else(|| "unknown".to_owned())
}

/// The trimmed value of an environment variable that is set to something.
fn env_value(name: &str) -> Option<String> {
    anvil_types::process_env::read(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The Windows account as `DOMAIN\user`, from `USERDOMAIN` and
/// `USERNAME`; `None` when either is not set. Like the user name, it is
/// what the environment says.
fn windows_user() -> Option<String> {
    Some(format!(
        "{}\\{}",
        env_value("USERDOMAIN")?,
        env_value("USERNAME")?
    ))
}

/// The session's model for its first line: the one name, or both names
/// with their roles.
fn models_text(targets: &Targets) -> String {
    if targets.is_one_model() {
        return targets.executor.name.clone();
    }
    format!(
        "{} (planner), {} (executor)",
        targets.planner.name, targets.executor.name
    )
}

/// SHA-256 of the running binary, computed once per process.
fn binary_sha256() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        let digest = std::env::current_exe().and_then(|path| {
            let mut file = std::fs::File::open(path)?;
            let mut hasher = sha2::Sha256::new();
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            Ok(hasher.finalize())
        });
        match digest {
            Ok(digest) => digest.iter().map(|b| format!("{b:02x}")).collect(),
            Err(_) => "unknown".to_owned(),
        }
    })
}

/// The command interpreter of Windows, by its full path so that nothing
/// on `PATH` or in the project can stand in for it.
const CMD: &str = r"C:\Windows\System32\cmd.exe";

/// The Windows version as `ver` prints it, such as `Microsoft Windows
/// [Version 10.0.26200.7171]`, read once per process; `unknown` when
/// `ver` cannot be run or prints nothing.
fn windows_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        let output = Command::new(CMD)
            .args(["/d", "/c", "ver"])
            .env_clear()
            .envs(anvil_types::child_env::vars())
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        output
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|version| !version.is_empty())
            .unwrap_or_else(|| "unknown".to_owned())
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use anvil_core::agent::{StuckDecision, StuckReason, StuckReport};
    use anvil_core::log::UNPARSED;
    use anvil_core::tools::ChangeKind;

    use super::*;

    #[test]
    fn the_windows_version_is_what_ver_prints() {
        let version = windows_version();
        assert!(
            version.starts_with("Microsoft Windows [Version ") && version.ends_with(']'),
            "{version}"
        );
        assert!(!version.contains('\n'), "one line: {version:?}");
    }

    #[test]
    fn the_binary_hash_is_64_hex_digits_or_unknown() {
        let hash = binary_sha256();
        assert!(
            hash == "unknown" || (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())),
            "{hash}"
        );
    }

    #[test]
    fn arguments_are_kept_in_full_by_name_two_levels_deep() {
        let arguments = arguments_of(
            r#"{"path":"src/lib.rs","content":"fn a() {}\n","limit":40,"nested":{"deep":[1,2]},"flag":true}"#,
        );
        let shown: Vec<(&str, &str)> = arguments
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("content", "fn a() {}\n"),
                ("flag", "true"),
                ("limit", "40"),
                ("nested", r#"{"deep":[1,2]}"#),
                ("path", "src/lib.rs"),
            ]
        );
        for raw in ["not json", "[1,2]", "\"text\"", ""] {
            assert_eq!(
                arguments_of(raw),
                BTreeMap::from([(UNPARSED.to_owned(), raw.to_owned())]),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn a_file_a_command_changed_is_marked_unless_the_plan_named_it() {
        let change = |kind, marker| {
            command_change(&CommandChange {
                path: "out.txt".to_owned(),
                kind,
                marker,
            })
        };
        assert_eq!(
            change(ChangeKind::Created, Marker::Unplanned),
            "created: out.txt (unplanned)"
        );
        assert_eq!(
            change(ChangeKind::Changed, Marker::Planned),
            "changed: out.txt"
        );
        assert_eq!(
            change(ChangeKind::Deleted, Marker::Violation),
            "deleted: out.txt (violation)"
        );
    }

    #[test]
    fn a_stuck_build_is_an_escalation_line_with_the_choice_and_the_next_model() {
        let event = LoopEvent::StuckReviewed {
            report: StuckReport {
                reason: StuckReason::TestRuns,
                step: Some("Run the tests".to_owned()),
                last_failure: "test result: FAILED".to_owned(),
                executor: "small".to_owned(),
                planner: Some("big".to_owned()),
            },
            decision: StuckDecision::PlannerForStep,
            model: "big".to_owned(),
        };
        let line = line_of(&event).expect("a stuck build is logged");
        assert_eq!(
            serde_json::to_string(&line).expect("json"),
            r#"{"event":"escalation","reason":"test_runs","step":"Run the tests","last_failure":"test result: FAILED","decision":"planner_for_step","model":"big"}"#
        );
    }

    #[test]
    fn a_violation_is_a_refusal_line_with_the_files_and_the_users_answer() {
        let event = LoopEvent::ViolationReviewed {
            changes: vec![CommandChange {
                path: ".env".to_owned(),
                kind: ChangeKind::Changed,
                marker: Marker::Violation,
            }],
            decision: ViolationDecision::End,
        };
        let Some(LogEvent::Refusal { refused, reason }) = line_of(&event) else {
            panic!("a violation is logged as a refusal");
        };
        assert!(refused.contains("a command changed a file it must not touch"));
        assert_eq!(
            reason,
            "changed: .env (violation); the user chose to end the task"
        );
    }

    #[test]
    fn an_undo_lists_every_file_with_what_happened_to_it() {
        let report = UndoReport {
            task: 2,
            request: "tidy up".to_owned(),
            restored: vec!["a.rs".to_owned()],
            deleted: vec!["new.rs".to_owned()],
            brought_back: vec!["old.rs".to_owned()],
            left_alone: vec!["mine.rs".to_owned()],
            failed: vec!["x.rs: access denied".to_owned()],
            not_restored: vec![CommandChange {
                path: "out.txt".to_owned(),
                kind: ChangeKind::Created,
                marker: Marker::Unplanned,
            }],
        };
        assert_eq!(
            undone_files(&report),
            [
                "restored: a.rs",
                "deleted: new.rs",
                "brought back: old.rs",
                "left alone, changed since the task: mine.rs",
                "could not be put back: x.rs: access denied",
                "left alone, created by a command: out.txt",
            ]
        );
    }

    #[test]
    fn a_value_that_is_not_text_and_a_repeated_name_are_logged_as_the_model_sent_them() {
        let arguments = arguments_of(
            r#"{"limit":1e3,"big":12345678901234567890123,"ratio":0.10,"list":[1, 2.50],"text":"a\nb"}"#,
        );
        let shown: Vec<(&str, &str)> = arguments
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("big", "12345678901234567890123"),
                ("limit", "1e3"),
                ("list", "[1, 2.50]"),
                ("ratio", "0.10"),
                ("text", "a\nb"),
            ]
        );
        // A name given twice: the tool reads the last value, so both must
        // be in the log, and the arguments are kept as one text.
        let twice = r#"{"path":"a.txt","content":"x","path":"b.txt"}"#;
        assert_eq!(
            arguments_of(twice),
            BTreeMap::from([(UNPARSED.to_owned(), twice.to_owned())])
        );
    }
}
