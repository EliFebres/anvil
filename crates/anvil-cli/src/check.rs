//! `anvil check`: one row per check, each failure with its fix.
//!
//! Three forms. With no argument it checks the installed policy the way a
//! session would use it ([`installed`]): the file, who can change it,
//! whether it parses, whether the model endpoint answers and serves the
//! model, the key variable and the log folder, then says in plain
//! sentences what the policy allows. With a file it validates a draft
//! ([`draft`]) without touching the network. With `--log` it verifies the
//! hash chain of session logs ([`logs`]).

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anvil_core::provider::models::{ServedModel, list_models};
use std::sync::Arc;

use anvil_core::context::collect_text;
use anvil_core::provider::{
    self, CompletionRequest, Egress, Message, ProviderError, TokenBudget, TokenSource, read_api_key,
};
use anvil_types::policy::{self, Auth, LoadedPolicy, ModelPolicy, ModelTarget};
use anvil_types::redact::Redactor;

/// Wall clock allowed for the model list request.
const LIST_TIMEOUT: Duration = Duration::from_secs(20);

/// The most tokens a deployment may answer the check's question with.
const PROBE_OUTPUT_TOKENS: u32 = 16;

/// How a check went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The check passed.
    Pass,
    /// The check failed; the row carries the fix.
    Fail,
    /// The check did not apply or could not run; the detail says why.
    Skip,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Skip => "SKIP",
        })
    }
}

/// One row of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// What was checked, such as `endpoint`.
    pub name: String,
    /// How it went.
    pub status: Status,
    /// What was found.
    pub detail: String,
    /// What to do about a failure.
    pub fix: Option<String>,
}

/// The rows, in order, and what the policy allows.
#[derive(Debug, Default)]
pub struct Report {
    /// The rows.
    pub checks: Vec<Check>,
    /// [`policy::Policy::summary`], once the policy parsed.
    pub summary: Option<String>,
}

impl Report {
    /// Adds a passing row.
    fn pass(&mut self, name: &str, detail: impl Into<String>) {
        self.push(name, Status::Pass, detail, None);
    }

    /// Adds a failing row with its fix.
    fn fail(&mut self, name: &str, detail: impl Into<String>, fix: impl Into<String>) {
        self.push(name, Status::Fail, detail, Some(fix.into()));
    }

    /// Adds a skipped row.
    fn skip(&mut self, name: &str, detail: impl Into<String>) {
        self.push(name, Status::Skip, detail, None);
    }

    /// Adds a row.
    fn push(&mut self, name: &str, status: Status, detail: impl Into<String>, fix: Option<String>) {
        self.checks.push(Check {
            name: name.to_owned(),
            status,
            detail: detail.into(),
            fix,
        });
    }

    /// How many rows failed.
    ///
    /// # Returns
    ///
    /// The count.
    pub fn failures(&self) -> usize {
        self.checks
            .iter()
            .filter(|check| check.status == Status::Fail)
            .count()
    }

    /// The process exit code for this report.
    ///
    /// # Returns
    ///
    /// 0 when no row failed, 1 otherwise.
    pub fn exit_code(&self) -> i32 {
        i32::from(self.failures() > 0)
    }

    /// The row with a name, for tests.
    #[cfg(test)]
    pub fn row(&self, name: &str) -> &Check {
        self.checks
            .iter()
            .find(|check| check.name == name)
            .unwrap_or_else(|| panic!("no `{name}` row in {:?}", self.checks))
    }

    /// The rows as aligned text, each failure followed by its fix, then
    /// one sentence with the result, then the summary of what the policy
    /// allows as the last line.
    ///
    /// # Returns
    ///
    /// The text, with a trailing newline.
    pub fn render(&self) -> String {
        let width = self
            .checks
            .iter()
            .map(|check| check.name.len())
            .max()
            .unwrap_or(0);
        let mut out = String::new();
        for check in &self.checks {
            out.push_str(&format!(
                "{:<4}  {:<width$}  {}\n",
                check.status, check.name, check.detail
            ));
            if let Some(fix) = &check.fix {
                out.push_str(&format!("      fix: {fix}\n"));
            }
        }
        out.push_str(&format!("\n{}\n", self.result()));
        if let Some(summary) = &self.summary {
            out.push_str(&format!("\n{summary}\n"));
        }
        out
    }

    /// The result in one sentence: ready, or how many rows failed.
    fn result(&self) -> String {
        let failed = self.failures();
        if failed > 0 {
            return format!(
                "Result: not ready. {failed} of {} checks failed; fix each FAIL row and run `anvil check` again.",
                self.checks.len()
            );
        }
        let skipped = self
            .checks
            .iter()
            .filter(|check| check.status == Status::Skip)
            .count();
        let passed = self.checks.len() - skipped;
        if skipped == 0 {
            format!("Result: ready. Every check passed ({passed}).")
        } else {
            format!(
                "Result: ready. Every check that applies passed ({passed}); {skipped} did not apply."
            )
        }
    }
}

/// Checks the policy at `path` the way a session would use it.
///
/// The rows are: the file exists, only an administrator can change it, it
/// parses, the endpoint answers, the model is served, the key variable is
/// set, the log folder takes a new file. A file that is not safely owned
/// is not trusted, so nothing it names is contacted or written: the rows
/// after it are skipped.
///
/// # Arguments
///
/// * `path` - The policy file; the binary passes the fixed system path.
///
/// # Returns
///
/// The report. Nothing here stops the process: a refusal or a failure is
/// a failed row.
pub async fn installed(path: &Path) -> Report {
    let mut report = Report::default();
    let shown = path.display();
    if std::fs::symlink_metadata(path).is_err() {
        report.fail(
            "policy file",
            format!("there is no file at {shown}"),
            format!(
                "an administrator installs the policy there, with `anvil setup` or by hand; {} describes both, and `anvil check <file>` validates a draft",
                policy::SETUP_DOC
            ),
        );
        for name in [
            "ownership",
            "parse",
            "endpoint",
            "model",
            "api key",
            "log folder",
        ] {
            report.skip(name, "not checked: there is no policy file");
        }
        return report;
    }
    report.pass("policy file", shown.to_string());
    let owned = match policy::ownership::check(path) {
        Ok(()) => {
            report.pass(
                "ownership",
                "only Administrators, SYSTEM and TrustedInstaller can change the file and its folder",
            );
            true
        }
        Err(detail) => {
            report.fail(
                "ownership",
                detail,
                "from an elevated prompt, make Administrators the owner of the file and its folder and remove every other write grant",
            );
            false
        }
    };
    let loaded = match policy::load(path) {
        Ok(loaded) => loaded,
        Err(error) => {
            report.fail("parse", error.to_string(), "correct the policy file");
            for name in ["endpoint", "model", "api key", "log folder"] {
                report.skip(name, "not checked: the policy does not parse");
            }
            return report;
        }
    };
    report.pass(
        "parse",
        format!(
            "a valid version {} policy, {}",
            loaded.policy.version,
            loaded.label()
        ),
    );
    report.summary = Some(loaded.policy.summary());
    for note in loaded.policy.notes() {
        if note.starts_with("[shell]") {
            report.pass("commands", note);
        }
    }
    if owned {
        session_rows(&mut report, &loaded).await;
    } else {
        for name in ["endpoint", "model", "api key", "log folder"] {
            report.skip(
                name,
                "not checked: the policy file is not safely owned, so nothing it names is contacted or written",
            );
        }
    }
    report
}

/// The rows about what a session needs from a loaded policy: the endpoint,
/// the model, the key variable and the log folder.
///
/// # Arguments
///
/// * `report` - The report to add to.
/// * `loaded` - The policy.
pub async fn session_rows(report: &mut Report, loaded: &LoadedPolicy) {
    let model = &loaded.policy.model;
    let key = match &model.api_key_env {
        None => {
            report.skip("api key", "the policy names no key variable");
            Ok(None)
        }
        Some(env) => match read_api_key(env) {
            Ok(key) => {
                report.pass("api key", format!("{env} is set"));
                Ok(Some(key))
            }
            Err(_) => {
                report.fail(
                    "api key",
                    format!("{env} is not set"),
                    format!("set the environment variable {env} to the API key"),
                );
                Err(())
            }
        },
    };
    match (Egress::from_model(model), model.endpoint.as_deref(), key) {
        (Err(error), _, _) => {
            report.fail(
                "endpoint",
                error.to_string(),
                "correct the [model] table in the policy",
            );
            report.skip("model", "not checked: the endpoint did not answer");
        }
        (Ok(_), _, Err(())) => {
            report.skip("endpoint", "not checked: the key variable is not set");
            report.skip("model", "not checked: the endpoint did not answer");
        }
        (Ok(egress), Some(endpoint), Ok(key)) => {
            let served = listed_models(report, endpoint, key.as_deref(), &egress).await;
            model_row(report, served, model);
        }
        // A Foundry resource has no list of deployments to ask for, so
        // each deployment is asked for one short answer.
        (Ok(egress), None, Ok(_)) => {
            report.pass(
                "endpoint",
                format!("{} (built from [model] resource)", egress.allowed()),
            );
            deployments_row(report, model, &egress).await;
        }
    }
    let dir = &loaded.policy.logs.dir;
    let share = if loaded.policy.logs.on_network_share() {
        "; it is a network share, so the logs leave this machine for that server"
    } else {
        ""
    };
    match probe_log_folder(dir) {
        Ok(()) => report.pass(
            "log folder",
            format!("{} takes a new file{share}", dir.display()),
        ),
        Err(error) => report.fail(
            "log folder",
            format!("{}{share}: {error}", dir.display()),
            "create the folder and let the people who run Anvil create and append files in it",
        ),
    }
}

/// Asks an OpenAI-compatible endpoint for its models and reports the
/// `endpoint` row.
async fn listed_models(
    report: &mut Report,
    endpoint: &str,
    key: Option<&str>,
    egress: &Egress,
) -> Option<Vec<ServedModel>> {
    match list_models(endpoint, key, egress, LIST_TIMEOUT).await {
        Ok(models) => {
            report.pass(
                "endpoint",
                format!(
                    "{} answers and lists {} model(s)",
                    egress.allowed(),
                    models.len()
                ),
            );
            Some(models)
        }
        Err(error) => {
            report.fail(
                "endpoint",
                format!("{}: {error}", egress.allowed()),
                "check that the server is running, that this machine can reach it, and that the key is valid",
            );
            None
        }
    }
}

/// The distinct models of a policy with the role each has, planner first.
fn models_of(model: &ModelPolicy) -> Vec<ModelTarget> {
    match model.targets() {
        Ok(targets) if targets.is_one_model() => vec![targets.executor],
        Ok(targets) => vec![targets.planner, targets.executor],
        Err(_) => Vec::new(),
    }
}

/// Reports the `model` row: whether the server lists every model the
/// policy names.
fn model_row(report: &mut Report, served: Option<Vec<ServedModel>>, model: &ModelPolicy) {
    let Some(served) = served else {
        report.skip("model", "not checked: the endpoint did not answer");
        return;
    };
    let wanted = models_of(model);
    let missing: Vec<&str> = wanted
        .iter()
        .map(|target| target.name.as_str())
        .filter(|name| !served.iter().any(|served| served.id == *name))
        .collect();
    if missing.is_empty() {
        let names: Vec<&str> = wanted.iter().map(|target| target.name.as_str()).collect();
        report.pass("model", format!("{} is served", names.join(" and ")));
        return;
    }
    let ids: Vec<&str> = served.iter().map(|served| served.id.as_str()).collect();
    report.fail(
        "model",
        format!("the server does not list {}", missing.join(" or ")),
        format!(
            "set the model name in the policy's [model] table to one of: {}",
            ids.join(", ")
        ),
    );
}

/// Reports the `model` row for a Foundry resource: signs in when the
/// policy asks for it, then asks each deployment for one short answer.
/// This is where a wrong deployment name or a missing role shows, before
/// a session depends on it.
async fn deployments_row(report: &mut Report, model: &ModelPolicy, egress: &Egress) {
    let sign_in = if model.auth == Some(Auth::Entra) {
        // `anvil check` has no project, so no folder is ruled out here;
        // a session rules out its project.
        let source = match TokenSource::locate(model, Path::new(""), Redactor::builtin()) {
            Ok(source) => source,
            Err(error) => {
                report.fail("model", error.to_string(), "see the message");
                return;
            }
        };
        if let Err(error) = source.token().await {
            report.fail(
                "model",
                error.to_string(),
                "run `az login`, then check again",
            );
            return;
        }
        Some(Arc::new(source))
    } else {
        None
    };
    let mut answered = Vec::new();
    for target in models_of(model) {
        let label = format!("{} deployment {}", target.role.as_str(), target.name);
        let request = CompletionRequest {
            system: String::new(),
            messages: vec![Message::user("Reply with the word OK.")],
            tools: Vec::new(),
            max_output_tokens: Some(PROBE_OUTPUT_TOKENS),
        };
        let budget = TokenBudget::shared(u64::MAX);
        let asked = match provider::from_policy(model, &target, sign_in.as_ref(), budget, egress) {
            Ok(provider) => tokio::time::timeout(LIST_TIMEOUT, collect_text(&*provider, request))
                .await
                .unwrap_or(Err(ProviderError::Timeout {
                    after_s: LIST_TIMEOUT.as_secs(),
                })),
            Err(error) => Err(error),
        };
        match asked {
            Ok(_) => answered.push(label),
            Err(error) => {
                report.fail(
                    "model",
                    format!("the {label} did not answer: {error}"),
                    "check the deployment name in the policy, that the deployment exists on the resource, and that the user has a role on it that allows inference",
                );
                return;
            }
        }
    }
    report.pass("model", format!("{} answered", answered.join(" and ")));
}

/// Creates a file in the log folder and appends to it, as a session does
/// with its log. The file removes itself, also from a folder where users
/// may add files but not delete them.
fn probe_log_folder(dir: &Path) -> std::io::Result<()> {
    anvil_types::private_fs::create_dir_all(dir)?;
    anvil_types::private_fs::probe(dir, &format!("anvil-check-{}.tmp", std::process::id()))
}

/// `anvil check <file>`: validates a draft policy and says what it allows.
///
/// Syntax, schema and values are checked; who owns the file is not, and
/// nothing is contacted.
///
/// # Arguments
///
/// * `path` - The draft.
///
/// # Returns
///
/// What to print and the exit code: 0 for a valid policy, 1 otherwise.
pub fn draft(path: &Path) -> (String, i32) {
    match policy::load(path) {
        Ok(loaded) => {
            let notes: String = loaded
                .policy
                .notes()
                .iter()
                .map(|note| format!("note: {note}\n"))
                .collect();
            (
                format!(
                    "ok: {} is a valid version {} policy, {}\n{notes}\n{}\n",
                    path.display(),
                    loaded.policy.version,
                    loaded.label(),
                    loaded.policy.summary()
                ),
                0,
            )
        }
        Err(error) => (format!("error: {error}\n"), 1),
    }
}

/// `anvil check --log <file or folder>`: verifies the hash chain of one
/// session log, or of every `*.jsonl` file under a folder.
///
/// # Arguments
///
/// * `path` - A log file, or a folder searched recursively.
///
/// # Returns
///
/// What to print and the exit code: 0 when every chain is intact and
/// every file is named for the user and the session of its lines, 1 at
/// the first break (named by file and line), when a file cannot be read,
/// or when a folder holds no log at all.
pub fn logs(path: &Path) -> (String, i32) {
    let files = if path.is_dir() {
        let mut files = Vec::new();
        if let Err(error) = log_files(path, &mut files) {
            return (format!("error: {}: {error}\n", path.display()), 1);
        }
        files.sort();
        if files.is_empty() {
            return (
                format!("error: no .jsonl file under {}\n", path.display()),
                1,
            );
        }
        files
    } else {
        vec![path.to_path_buf()]
    };
    let mut out = String::new();
    for file in &files {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) => {
                out.push_str(&format!("error: {}: {error}\n", file.display()));
                return (out, 1);
            }
        };
        let lines = match anvil_core::log::verify(&text) {
            Ok(lines) => lines,
            Err(error) => {
                out.push_str(&format!("broken: {}: {error}\n", file.display()));
                return (out, 1);
            }
        };
        let misnamed = lines.first().and_then(|first| {
            anvil_core::log::file_name_refusal(file, &first.record.user, &first.record.session)
        });
        if let Some(reason) = misnamed {
            out.push_str(&format!("broken: {}: {reason}\n", file.display()));
            return (out, 1);
        }
        out.push_str(&format!(
            "ok: {}: chain intact, {} lines, last hash {}\n",
            file.display(),
            lines.len(),
            lines.last().map_or("", |line| line.hash.as_str())
        ));
    }
    out.push_str(
        "An intact chain shows no line was edited, removed or moved, and none was added after the end of a session. It cannot show that lines were cut from the end or that a whole file was rewritten or deleted.\n",
    );
    (out, 0)
}

/// Every `*.jsonl` file under `dir`, recursively.
fn log_files(dir: &Path, into: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            log_files(&path, into)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("jsonl"))
        {
            into.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
