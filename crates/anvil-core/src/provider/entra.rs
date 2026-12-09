//! Entra ID sign-in: an access token for Microsoft Foundry, asked of the
//! Azure CLI the user signed in with (`az login`).
//!
//! Security rules this module enforces:
//!
//! - Anvil never talks to the Microsoft sign-in service and never holds a
//!   refresh token. The Azure CLI does both; Anvil asks it for one
//!   short-lived access token at a time.
//! - The CLI is started directly, without a shell line Anvil builds, from
//!   a cleared environment and with the fixed arguments of [`TOKEN_ARGS`].
//!   Nothing a user or a model typed is on its command line.
//! - The file started is the one the policy names in `[model] azure_cli`,
//!   or the standard install location. `PATH` and the current folder are
//!   never searched, and a file inside the project is refused, because a
//!   model can write files there.
//! - A token lives in memory only. Each one is handed to the redactor
//!   before it is used, so it cannot reach the model, the screen or the
//!   session log in clear text, and it is attached to a request only for
//!   the `host:port` of its model (`net::HttpRequest::api_key`).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anvil_types::child_env;
use anvil_types::policy::ModelPolicy;
use anvil_types::redact::Redactor;
use serde::Deserialize;
use thiserror::Error;

/// What the token is for: every Foundry route accepts a token for this
/// resource (the scope `https://ai.azure.com/.default`).
pub const TOKEN_RESOURCE: &str = "https://ai.azure.com";

/// The complete argument list the Azure CLI is started with.
pub const TOKEN_ARGS: [&str; 6] = [
    "account",
    "get-access-token",
    "--resource",
    TOKEN_RESOURCE,
    "--output",
    "json",
];

/// Where the Azure CLI installer puts `az.cmd`, 64-bit first.
pub const STANDARD_LOCATIONS: [&str; 2] = [
    r"C:\Program Files\Microsoft SDKs\Azure\CLI2\wbin\az.cmd",
    r"C:\Program Files (x86)\Microsoft SDKs\Azure\CLI2\wbin\az.cmd",
];

/// A token is replaced when it has less than this long to live, so a
/// request that starts now does not carry a token that expires on the way.
pub const REFRESH_MARGIN_S: i64 = 300;

/// How long a token is used when the CLI does not say when it expires
/// (versions before 2.54.0 print no `expires_on`).
const LIFETIME_WHEN_UNSTATED_S: i64 = 600;

/// How long the Azure CLI may take to answer.
const CLI_TIMEOUT: Duration = Duration::from_secs(60);

/// The most characters of the CLI's own error text that are shown.
const MAX_DETAIL_CHARS: usize = 300;

/// The kind the redactor reports for a token it removed.
const REDACTION_KIND: &str = "entra_token";

/// Why no token could be had.
#[derive(Debug, Error)]
pub enum SignInError {
    /// No Azure CLI at the policy's path or the standard locations.
    #[error(
        "the Azure CLI was not found at {tried}. Install the Azure CLI, or set [model] azure_cli in the policy to the full path of az.cmd"
    )]
    NotFound {
        /// The paths that were tried.
        tried: String,
    },
    /// The CLI's file lies inside the project.
    #[error(
        "the Azure CLI at {path} lies inside the project folder, where a model can write files; Anvil starts only a copy installed outside it"
    )]
    InsideProject {
        /// The file.
        path: PathBuf,
    },
    /// The CLI could not be started.
    #[error("the Azure CLI at {path} could not be started: {reason}")]
    Start {
        /// The file.
        path: PathBuf,
        /// What Windows said.
        reason: String,
    },
    /// The CLI did not answer in time.
    #[error(
        "the Azure CLI did not answer within {seconds} seconds. Run `az account get-access-token --resource https://ai.azure.com` in a terminal to see why"
    )]
    TimedOut {
        /// The limit.
        seconds: u64,
    },
    /// The CLI ended with an error, which is what it does when nobody is
    /// signed in or the sign-in has expired.
    #[error(
        "the Azure CLI gave no token ({detail}). Run `az login` in a terminal, then start Anvil again"
    )]
    NotSignedIn {
        /// The first line of what the CLI said, redacted.
        detail: String,
    },
    /// The CLI succeeded but did not print a token.
    #[error(
        "the Azure CLI answered without a token. Run `az account get-access-token --resource https://ai.azure.com` in a terminal to check it, and update the Azure CLI if it is old"
    )]
    NoToken,
}

/// One access token and when it stops being valid.
struct Token {
    /// The token.
    value: String,
    /// The end of its life, in seconds since 1970.
    expires_on: i64,
}

/// What `az account get-access-token --output json` prints, as far as
/// Anvil reads it.
#[derive(Deserialize)]
struct CliAnswer {
    #[serde(rename = "accessToken")]
    access_token: String,
    /// Seconds since 1970. Absent before Azure CLI 2.54.0.
    expires_on: Option<i64>,
}

/// The session's source of Entra access tokens.
pub struct TokenSource {
    /// The `az.cmd` that is started.
    program: PathBuf,
    /// Learns every token, so none is shown or logged.
    redactor: Redactor,
    /// The token in use. The lock is held while the CLI runs, so two
    /// requests that start together make one CLI call.
    current: tokio::sync::Mutex<Option<Token>>,
}

impl std::fmt::Debug for TokenSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenSource")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl TokenSource {
    /// Finds the Azure CLI and makes the source. No program is started
    /// here.
    ///
    /// # Arguments
    ///
    /// * `model` - The policy's `[model]` table; its `azure_cli`, when set,
    ///   is the only path tried.
    /// * `project` - The project folder, which may not hold the CLI.
    /// * `redactor` - The session's redactor, which learns every token.
    ///
    /// # Returns
    ///
    /// The source.
    ///
    /// # Errors
    ///
    /// [`SignInError::NotFound`] when no file is there, and
    /// [`SignInError::InsideProject`] when the file is in the project.
    pub fn locate(
        model: &ModelPolicy,
        project: &Path,
        redactor: Redactor,
    ) -> Result<Self, SignInError> {
        let candidates: Vec<PathBuf> = match &model.azure_cli {
            Some(path) => vec![path.clone()],
            None => STANDARD_LOCATIONS.iter().map(PathBuf::from).collect(),
        };
        let not_found = || SignInError::NotFound {
            tried: candidates
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(" or "),
        };
        let found = candidates
            .iter()
            .find(|path| path.is_absolute() && path.is_file())
            .ok_or_else(not_found)?;
        // Resolved, so a link that leads into the project is seen as what
        // it is, and so the file started is the file that was checked.
        let program = std::fs::canonicalize(found).map_err(|_| not_found())?;
        if let Ok(project) = std::fs::canonicalize(project)
            && program.starts_with(&project)
        {
            return Err(SignInError::InsideProject { path: program });
        }
        Ok(Self {
            program,
            redactor,
            current: tokio::sync::Mutex::new(None),
        })
    }

    /// A token that is valid for at least [`REFRESH_MARGIN_S`] more
    /// seconds: the one in memory, or a new one from the Azure CLI.
    ///
    /// # Returns
    ///
    /// The token.
    ///
    /// # Errors
    ///
    /// A [`SignInError`] that says what to do, most often to run
    /// `az login`.
    pub async fn token(&self) -> Result<String, SignInError> {
        let mut current = self.current.lock().await;
        if let Some(token) = current.as_ref()
            && is_fresh(token.expires_on, now())
        {
            return Ok(token.value.clone());
        }
        // Dropped first, so a failed refresh never leaves an old token in
        // use.
        *current = None;
        let token = self.ask_cli().await?;
        self.redactor.add_secret(REDACTION_KIND, &token.value);
        let value = token.value.clone();
        *current = Some(token);
        Ok(value)
    }

    /// Runs the Azure CLI once and reads the token it prints.
    async fn ask_cli(&self) -> Result<Token, SignInError> {
        let mut command = tokio::process::Command::new(&self.program);
        command.args(TOKEN_ARGS).env_clear().envs(child_env::vars());
        // The CLI's own folder, never the project: nothing the project
        // holds is found by a relative name.
        if let Some(folder) = self.program.parent() {
            command.current_dir(folder);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let running = command.output();
        let output = match tokio::time::timeout(CLI_TIMEOUT, running).await {
            Err(_elapsed) => {
                return Err(SignInError::TimedOut {
                    seconds: CLI_TIMEOUT.as_secs(),
                });
            }
            Ok(Err(error)) => {
                return Err(SignInError::Start {
                    path: self.program.clone(),
                    reason: error.to_string(),
                });
            }
            Ok(Ok(output)) => output,
        };
        if !output.status.success() {
            return Err(SignInError::NotSignedIn {
                detail: self.detail(&String::from_utf8_lossy(&output.stderr)),
            });
        }
        // What the CLI printed is never shown, also when it cannot be
        // read: it may hold a token.
        let answer: CliAnswer =
            serde_json::from_slice(&output.stdout).map_err(|_| SignInError::NoToken)?;
        if answer.access_token.trim().is_empty() {
            return Err(SignInError::NoToken);
        }
        Ok(Token {
            value: answer.access_token,
            expires_on: answer
                .expires_on
                .unwrap_or_else(|| now() + LIFETIME_WHEN_UNSTATED_S),
        })
    }

    /// The first line of the CLI's error text that says something,
    /// redacted and cut short.
    fn detail(&self, stderr: &str) -> String {
        let line = stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("it ended with an error and said nothing");
        let redacted = self.redactor.redact(line).text;
        redacted.chars().take(MAX_DETAIL_CHARS).collect()
    }
}

/// Whether a token that expires at `expires_on` may still be used at
/// `now`, both in seconds since 1970.
fn is_fresh(expires_on: i64, now: i64) -> bool {
    expires_on - now > REFRESH_MARGIN_S
}

/// The time in seconds since 1970.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::model_policy;

    /// A token in the shape Entra issues, so the built-in shapes are
    /// tested too.
    const TOKEN: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiJodHRwczovL2FpLmF6dXJlLmNvbSJ9.c2lnbmF0dXJlLW9mLXRoZS10b2tlbg";

    /// A folder with a stand-in `az.cmd` that appends its arguments to
    /// `calls.txt` beside it and then runs `body`.
    fn fake_cli(body: &str) -> (tempfile::TempDir, ModelPolicy) {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("az.cmd");
        let script = format!("@echo off\r\necho %*>>\"%~dp0calls.txt\"\r\n{body}\r\n");
        std::fs::write(&path, script).expect("write");
        let model = ModelPolicy {
            azure_cli: Some(path),
            ..model_policy("https://unused.example")
        };
        (dir, model)
    }

    /// The batch line that prints a token answer.
    fn prints_token(expires_on: i64) -> String {
        format!(
            "echo {{\"accessToken\": \"{TOKEN}\", \"expiresOn\": \"2099-01-01 00:00:00.000000\", \"expires_on\": {expires_on}, \"tenant\": \"t\", \"tokenType\": \"Bearer\"}}"
        )
    }

    /// The lines of `calls.txt`: one for each time the CLI ran.
    fn calls(dir: &tempfile::TempDir) -> Vec<String> {
        std::fs::read_to_string(dir.path().join("calls.txt"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim().to_owned())
            .collect()
    }

    fn source(model: &ModelPolicy, redactor: &Redactor) -> TokenSource {
        let project = tempfile::tempdir().expect("project");
        TokenSource::locate(model, project.path(), redactor.clone()).expect("found")
    }

    #[tokio::test]
    async fn a_token_is_fetched_once_with_the_fixed_arguments_and_reused() {
        let (dir, model) = fake_cli(&prints_token(4_102_444_800));
        let source = source(&model, &Redactor::builtin());
        assert_eq!(source.token().await.expect("a token"), TOKEN);
        assert_eq!(source.token().await.expect("a token"), TOKEN);
        assert_eq!(
            calls(&dir),
            ["account get-access-token --resource https://ai.azure.com --output json"],
            "one call, with exactly the fixed arguments"
        );
    }

    #[tokio::test]
    async fn a_token_near_its_expiry_is_replaced_before_the_next_request() {
        // The stand-in's token expired in 1970, so every request needs a
        // new one.
        let (dir, model) = fake_cli(&prints_token(1));
        let source = source(&model, &Redactor::builtin());
        source.token().await.expect("a token");
        source.token().await.expect("a token");
        assert_eq!(calls(&dir).len(), 2);
        assert!(is_fresh(10_000, 10_000 - REFRESH_MARGIN_S - 1));
        assert!(!is_fresh(10_000, 10_000 - REFRESH_MARGIN_S));
        assert!(!is_fresh(10_000, 20_000));
    }

    #[tokio::test]
    async fn every_token_is_handed_to_the_redactor_and_never_printed() {
        // A token of no known shape: only the exact value can remove it.
        let odd = "opaque-token-value-0123456789";
        let (_dir, model) = fake_cli(&format!(
            "echo {{\"accessToken\": \"{odd}\", \"expires_on\": 4102444800}}"
        ));
        let redactor = Redactor::builtin();
        assert!(redactor.redact(odd).text.contains(odd));
        let source = source(&model, &redactor);
        let token = source.token().await.expect("a token");
        assert_eq!(token, odd);
        let shown = redactor.redact(&format!("Authorization: Bearer {token}"));
        assert!(!shown.text.contains(odd), "{}", shown.text);
        assert!(!format!("{source:?}").contains(odd));
    }

    #[tokio::test]
    async fn a_cli_that_is_not_signed_in_says_to_run_az_login() {
        let (_dir, model) = fake_cli(&format!(
            "echo ERROR: Please run 'az login' to setup account. {TOKEN} 1>&2\r\nexit /b 1"
        ));
        let source = source(&model, &Redactor::builtin());
        let error = source.token().await.expect_err("not signed in");
        assert!(matches!(error, SignInError::NotSignedIn { .. }), "{error}");
        let text = error.to_string();
        assert!(text.contains("Run `az login`"), "{text}");
        assert!(!text.contains(TOKEN), "the CLI's text is redacted: {text}");
    }

    #[tokio::test]
    async fn an_answer_without_a_token_is_an_error_that_shows_nothing_printed() {
        for body in [
            "echo secret-looking-output-that-is-not-json",
            "echo {\"accessToken\": \"\", \"expires_on\": 4102444800}",
            "echo {\"expires_on\": 4102444800}",
        ] {
            let (_dir, model) = fake_cli(body);
            let source = source(&model, &Redactor::builtin());
            let error = source.token().await.expect_err(body);
            assert!(matches!(error, SignInError::NoToken), "{error}");
            assert!(!error.to_string().contains("secret-looking"), "{error}");
        }
    }

    #[test]
    fn a_missing_cli_names_the_policy_key_and_starts_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        let model = ModelPolicy {
            azure_cli: Some(dir.path().join("az.cmd")),
            ..model_policy("https://unused.example")
        };
        let error = TokenSource::locate(&model, dir.path(), Redactor::builtin())
            .expect_err("no file there");
        assert!(matches!(error, SignInError::NotFound { .. }), "{error}");
        assert!(error.to_string().contains("[model] azure_cli"), "{error}");
    }

    #[test]
    fn a_cli_inside_the_project_or_at_a_relative_path_is_refused() {
        let (dir, model) = fake_cli("echo should-never-run");
        // The project is the folder that holds the stand-in, or one above.
        for project in [dir.path().to_path_buf(), dir.path().join("..")] {
            let error = TokenSource::locate(&model, &project, Redactor::builtin())
                .expect_err("inside the project");
            assert!(
                matches!(error, SignInError::InsideProject { .. }),
                "{error}"
            );
        }
        let relative = ModelPolicy {
            azure_cli: Some(PathBuf::from("az.cmd")),
            ..model
        };
        let elsewhere = tempfile::tempdir().expect("project");
        let error = TokenSource::locate(&relative, elsewhere.path(), Redactor::builtin())
            .expect_err("a relative path is never searched for");
        assert!(matches!(error, SignInError::NotFound { .. }), "{error}");
        assert!(calls(&dir).is_empty(), "nothing was started");
    }

    #[test]
    fn the_standard_locations_are_fixed_absolute_paths_to_az_cmd() {
        for location in STANDARD_LOCATIONS {
            let path = Path::new(location);
            assert!(path.is_absolute(), "{location}");
            assert!(location.starts_with(r"C:\Program Files"), "{location}");
            assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("az.cmd"));
        }
        assert!(
            TOKEN_ARGS
                .iter()
                .all(|arg| !arg.contains(['%', '&', '|', '"', ' ']))
        );
    }
}
