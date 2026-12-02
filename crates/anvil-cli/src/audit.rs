//! The session log: what the loop, the permission check and the plan gate
//! did, as chained records in one file under the policy's `[logs] dir`.
//!
//! Everything here translates and decides when to stop; the record, its
//! canonical form and the chain live in `anvil_audit::audit`. The log is
//! always required: a session does not start when its file cannot be
//! opened, and stops at the first write that fails.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use anvil_audit::audit::{
    AuditEvent, AuditLog, Content, Identity, ProviderEntry, session_log_path,
};
use anvil_core::agent::{IncompleteReason, LoopEvent, PlanDecision, Status};
use anvil_core::guard::DataGuard;
use anvil_core::provider::{StopReason, Usage};
use anvil_core::tools::{CallGate, DecisionScope, PermissionDecision, ToolOutcome};
use anvil_types::policy::LoadedPolicy;
use anyhow::bail;
use sha2::Digest as _;
use tokio::sync::watch;

use crate::wiring::Wiring;

/// The agent name of every record: one model, one conversation.
pub const MAIN_AGENT: &str = "main";

/// The name records give the one model the policy names.
const MODEL: &str = "model";

/// One session's log and what it needs to translate events.
pub struct SessionAudit {
    /// The log.
    log: AuditLog,
    /// Where the log is written, for messages.
    path: PathBuf,
    /// Redacts text before it is measured, and counts what was redacted.
    guard: DataGuard,
    /// Where the model's requests go.
    model: ProviderEntry,
    /// The guard's count at the previous model request.
    redactions_seen: AtomicU64,
    /// Set to the reason once a write fails; the session stops.
    stop: watch::Sender<Option<String>>,
}

impl SessionAudit {
    /// Opens the session's log before anything else happens in it.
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
    /// The log, at `<logs dir>\<date>\<time>-<user>-<session>.jsonl`.
    ///
    /// # Errors
    ///
    /// When the file cannot be created or opened. The session must not
    /// start then.
    pub fn open(
        wiring: &Wiring,
        session: &str,
        started: chrono::DateTime<chrono::Local>,
    ) -> anyhow::Result<Self> {
        let policy = &wiring.policy;
        let identity = identity(policy);
        let path = session_log_path(&policy.policy.logs.dir, started, &identity.user, session);
        let log = match AuditLog::open(session, identity, &path) {
            Ok(log) => log,
            Err(error) => bail!(
                "the session does not start: its log cannot be opened under the policy's [logs] dir: {error}. Ask an administrator to check that {} exists and that you may create files in it",
                policy.policy.logs.dir.display()
            ),
        };
        Ok(Self::over(wiring, log, path))
    }

    /// A session log over a log the caller built.
    fn over(wiring: &Wiring, log: AuditLog, path: PathBuf) -> Self {
        let model = &wiring.policy.policy.model;
        Self {
            log,
            path,
            guard: wiring.guard.clone(),
            model: ProviderEntry {
                name: MODEL.to_owned(),
                host: wiring.egress.allowed().to_owned(),
                model: model.name.clone(),
            },
            redactions_seen: AtomicU64::new(wiring.guard.redaction_count()),
            stop: watch::channel(None).0,
        }
    }

    /// A session log over a log the caller built, for tests that make
    /// writes fail.
    #[cfg(test)]
    pub fn with_log(wiring: &Wiring, log: AuditLog) -> Self {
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

    /// Records the session's start: the model, where its requests go and
    /// the policy settings in force.
    ///
    /// # Arguments
    ///
    /// * `wiring` - The session's wiring.
    pub fn start(&self, wiring: &Wiring) {
        let rules = &wiring.policy.policy;
        let flags = BTreeMap::from([
            (
                "shell_mode".to_owned(),
                rules.shell.mode.as_str().to_owned(),
            ),
            (
                "approvals_edits".to_owned(),
                rules.approvals.edits.as_str().to_owned(),
            ),
            (
                "approvals_commands".to_owned(),
                rules.approvals.commands.as_str().to_owned(),
            ),
            (
                "session_tokens".to_owned(),
                rules.limits.session_tokens.to_string(),
            ),
        ]);
        self.record(AuditEvent::SessionStart {
            mode: "run".to_owned(),
            providers: vec![self.model.clone()],
            roles: BTreeMap::new(),
            flags,
        });
    }

    /// Records the task the user gave.
    ///
    /// # Arguments
    ///
    /// * `text` - The task as typed; it is redacted before it is measured,
    ///   and only its size and digest are kept.
    pub fn prompt(&self, text: &str) {
        self.record(AuditEvent::PromptSubmitted {
            content: Content::of(&self.guard.scrub(text)),
        });
    }

    /// Records a loop event, if it is one the log keeps.
    ///
    /// # Arguments
    ///
    /// * `event` - The event.
    pub fn event(&self, event: &LoopEvent) {
        let record = match event {
            LoopEvent::TurnFinished {
                stop_reason, usage, ..
            } => self.model_request(*usage, stop_reason),
            LoopEvent::Compacted { usage, .. } => self.model_request(*usage, &StopReason::EndTurn),
            LoopEvent::ToolStarted { call } => AuditEvent::ToolCall {
                call_id: call.id.clone(),
                tool: call.name.clone(),
                arguments: Content::of(&self.guard.scrub(&call.arguments_json)),
            },
            LoopEvent::ToolFinished {
                call_id,
                name,
                outcome,
                stats,
                ..
            } => AuditEvent::ToolResult {
                call_id: call_id.clone(),
                tool: name.clone(),
                outcome: outcome_label(*outcome).to_owned(),
                error: !matches!(outcome, ToolOutcome::Completed),
                bytes: u64::try_from(stats.bytes).unwrap_or(u64::MAX),
                sha256: stats.sha256.iter().map(|b| format!("{b:02x}")).collect(),
                truncated: stats.truncated,
                exit_code: stats.exit_code,
            },
            LoopEvent::FileChanged {
                call_id,
                path,
                before,
                after,
            } => AuditEvent::FileChange {
                call_id: call_id.clone(),
                path: path.clone(),
                before: before.clone(),
                after: after.clone(),
            },
            _ => return,
        };
        self.record(record);
    }

    /// A model request record, counting the secrets redacted since the
    /// previous one.
    fn model_request(&self, usage: Option<Usage>, stop_reason: &StopReason) -> AuditEvent {
        let now = self.guard.redaction_count();
        let before = self.redactions_seen.swap(now, Ordering::Relaxed);
        let usage = usage.unwrap_or_default();
        AuditEvent::ModelRequest {
            role: MODEL.to_owned(),
            provider: MODEL.to_owned(),
            host: self.model.host.clone(),
            model: self.model.model.clone(),
            input_tokens: usage.input,
            output_tokens: usage.output,
            cached_tokens: usage.cached,
            stop_reason: stop_label(stop_reason).to_owned(),
            redactions: now.saturating_sub(before),
        }
    }

    /// Records a permission decision and, when the policy's allowlist
    /// refused the call, a policy refusal naming the key.
    ///
    /// # Arguments
    ///
    /// * `decision` - What the permission check decided.
    pub fn decision(&self, decision: &PermissionDecision) {
        let allowed = matches!(decision.scope, DecisionScope::Once | DecisionScope::Session);
        self.record(AuditEvent::PermissionDecision {
            tool: decision.tool.clone(),
            decision: if allowed { "allow" } else { "deny" }.to_owned(),
            scope: scope_label(decision.scope).to_owned(),
            source: decision.source.as_str().to_owned(),
        });
        if decision.scope == DecisionScope::Blocked {
            self.record(AuditEvent::PolicyRefusal {
                what: format!("a `{}` call", decision.tool),
                key: "shell.allow".to_owned(),
            });
        }
    }

    /// Records a plan answer. Only a person answers, so the record's
    /// `answered_by` is always `user`.
    ///
    /// # Arguments
    ///
    /// * `decision` - The answer.
    pub fn plan(&self, decision: &PlanDecision) {
        let decision = match decision {
            PlanDecision::Approve => "approved",
            PlanDecision::Revise(_) => "revise",
            PlanDecision::Abort => "rejected",
        };
        self.record(AuditEvent::PlanApproval {
            decision: decision.to_owned(),
            answered_by: "user".to_owned(),
        });
    }

    /// Records how the session ended.
    ///
    /// # Arguments
    ///
    /// * `status` - The loop's final status.
    pub fn end(&self, status: &Status) {
        self.record(AuditEvent::SessionEnd {
            outcome: outcome_text(status),
        });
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

    /// Appends one record. A failure stops the log and the session with it.
    fn record(&self, event: AuditEvent) {
        if let Err(error) = self.log.append(MAIN_AGENT, event) {
            tracing::error!(%error, "the session log cannot be written; stopping the session");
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

impl anvil_core::tools::PermissionObserver for SessionAudit {
    fn decided(&self, decision: &PermissionDecision) {
        self.decision(decision);
    }
}

impl CallGate for SessionAudit {
    fn refusal(&self) -> Option<String> {
        self.failure()
            .map(|detail| format!("refused: the session log cannot be written ({detail})"))
    }
}

/// Who and what produces this process's records.
///
/// The user and host come from the environment (`USERNAME` and
/// `COMPUTERNAME`), as Windows reports them to a process; a user who
/// controls the environment can change them.
///
/// # Arguments
///
/// * `policy` - The policy in force.
///
/// # Returns
///
/// The identity.
pub fn identity(policy: &LoadedPolicy) -> Identity {
    Identity {
        user: env_or_unknown("USERNAME"),
        host: env_or_unknown("COMPUTERNAME"),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        commit: crate::cli::BUILD_COMMIT.unwrap_or("unknown").to_owned(),
        binary_sha256: binary_sha256().to_owned(),
        policy: policy.label(),
    }
}

/// The value of an environment variable, or `unknown` when it is not set
/// to anything.
fn env_or_unknown(name: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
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
            Err(error) => {
                tracing::warn!(%error, "cannot hash the running binary");
                "unknown".to_owned()
            }
        }
    })
}

/// The record name of a scope.
fn scope_label(scope: DecisionScope) -> &'static str {
    match scope {
        DecisionScope::Once => "once",
        DecisionScope::Session => "session",
        DecisionScope::Deny => "deny",
        DecisionScope::Blocked => "blocked",
    }
}

/// The record name of a stop reason.
fn stop_label(reason: &StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::ToolUse => "tool_use",
        StopReason::MaxTokens => "max_tokens",
        StopReason::Other(_) => "other",
    }
}

/// The record name of a tool outcome.
fn outcome_label(outcome: ToolOutcome) -> &'static str {
    match outcome {
        ToolOutcome::Completed => "completed",
        ToolOutcome::Failed => "failed",
        ToolOutcome::DeclinedByUser => "declined_by_user",
        ToolOutcome::Blocked => "blocked",
        ToolOutcome::UnknownTool => "unknown_tool",
        ToolOutcome::InvalidArguments => "invalid_arguments",
    }
}

/// How a session ended, as its last record says it: a word, and for a run
/// that did not finish the reason as a tag, never free text.
fn outcome_text(status: &Status) -> String {
    let tag = |reason: &IncompleteReason| match reason {
        IncompleteReason::TurnBudget { .. } => "turn_budget",
        IncompleteReason::TokenBudget { .. } => "token_budget",
        IncompleteReason::SessionBudget { .. } => "session_budget",
        IncompleteReason::PlanRejected => "plan_rejected",
        IncompleteReason::Unexpected { .. } => "stopped",
    };
    match status {
        Status::Done => "done".to_owned(),
        Status::Incomplete { reason } => format!("incomplete: {}", tag(reason)),
        Status::Denied { reason } => format!("denied: {}", tag(reason)),
        Status::ProviderError { .. } => "provider_error".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wiring::tests::policy_in;

    #[test]
    fn the_identity_names_this_build_the_user_the_machine_and_the_policy() {
        let dir = tempfile::tempdir().expect("dir");
        let policy = policy_in(dir.path(), "");
        let identity = identity(&policy);
        assert_eq!(identity.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(identity.policy, format!("sha256:{}", policy.sha256));
        assert!(
            identity.binary_sha256 == "unknown"
                || (identity.binary_sha256.len() == 64
                    && identity
                        .binary_sha256
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit())),
            "{}",
            identity.binary_sha256
        );
        assert_eq!(
            identity.user,
            std::env::var("USERNAME").unwrap_or_else(|_| "unknown".to_owned())
        );
        assert_eq!(
            identity.host,
            std::env::var("COMPUTERNAME").unwrap_or_else(|_| "unknown".to_owned())
        );
    }

    #[test]
    fn the_last_record_names_the_outcome_as_a_tag_never_free_text() {
        assert_eq!(outcome_text(&Status::Done), "done");
        assert_eq!(
            outcome_text(&Status::Incomplete {
                reason: IncompleteReason::PlanRejected
            }),
            "incomplete: plan_rejected"
        );
        assert_eq!(
            outcome_text(&Status::Denied {
                reason: IncompleteReason::Unexpected {
                    detail: "cancelled by the user at C:\\secret\\path".to_owned()
                }
            }),
            "denied: stopped"
        );
    }
}
