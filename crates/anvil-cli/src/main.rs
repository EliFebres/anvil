//! `anvil`: a coding agent harness for open-weight models in regulated,
//! restricted-network environments. Argument parsing and wiring only.

#[cfg(not(windows))]
compile_error!("Anvil supports Windows only.");

mod check;
mod cli;
mod commands;
#[cfg(test)]
mod fake_model_tests;
mod frontend;
mod log;
#[cfg(test)]
mod session_tests;
mod setup;
mod tui;
mod wiring;

use std::path::Path;
use std::sync::Arc;

use anvil_types::policy::{self, LoadedPolicy};
use clap::Parser;
use crossterm::tty::IsTty;

use crate::cli::{Cli, Command};
use crate::wiring::Wiring;

/// Exit code when Anvil refuses to start or a check fails.
const FAILURE: i32 = 1;

fn main() {
    let cli = Cli::parse();
    let code = match start(cli) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            FAILURE
        }
    };
    std::process::exit(code);
}

/// Why `anvil run` cannot start here, if it cannot.
///
/// A session needs a person: the plan is approved and tool calls are
/// answered in the full-screen UI, which needs a terminal on both ends.
///
/// # Arguments
///
/// * `stdin_is_terminal` - Whether standard input is a terminal.
/// * `stdout_is_terminal` - Whether standard output is a terminal.
///
/// # Returns
///
/// The reason, or `None` when a session can start.
fn run_refusal(stdin_is_terminal: bool, stdout_is_terminal: bool) -> Option<String> {
    let reason = if !stdin_is_terminal {
        "standard input is not a terminal"
    } else if !stdout_is_terminal {
        "standard output is not a terminal"
    } else {
        return None;
    };
    Some(format!(
        "`anvil run` needs a terminal: {reason}. A person sends each request, approves its plan and answers each permission prompt, so there is no unattended mode; no session was started"
    ))
}

/// Why `anvil setup` cannot ask its questions here.
///
/// # Returns
///
/// The message, which names the way to configure Anvil without a terminal.
fn setup_refusal() -> String {
    "`anvil setup` asks its questions in a terminal, and standard input is not one. To configure Anvil without a terminal, edit policy.example.toml, validate it with `anvil check <file>` and install it as docs/SETUP.md describes; nothing was written".to_owned()
}

/// Loads the policy a session runs under, after checking that only an
/// administrator can change it.
///
/// The binary passes the one fixed system path; no flag, environment
/// variable or file names another. Tests pass a path of their own.
///
/// # Arguments
///
/// * `path` - The policy file.
///
/// # Returns
///
/// The policy.
///
/// # Errors
///
/// When there is no file, it is not safely owned, it cannot be read, it
/// does not parse, it has an unknown key or it names another version. The
/// message says what is wrong and what to do, and that Anvil did not start.
fn load_policy(path: &Path) -> anyhow::Result<LoadedPolicy> {
    policy::load_checked(path).map_err(|error| anyhow::anyhow!("Anvil does not start: {error}"))
}

/// Worker threads of the async runtime. A session waits on one model
/// request and a few tool calls at a time, so a small fixed number is
/// enough on any machine.
const WORKER_THREADS: usize = 4;

/// The async runtime, built with every setting stated here.
///
/// tokio's default constructor takes its worker count from the
/// `TOKIO_WORKER_THREADS` environment variable and panics when that is
/// `0`. A stated count means the variable is never read.
///
/// # Errors
///
/// When the operating system cannot start the runtime's threads.
fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .enable_all()
        .build()
}

/// Runs the command and returns its exit code.
///
/// Every command first joins the job that ends started programs with
/// Anvil ([`anvil_core::job`]). `anvil run` then loads the policy:
/// without a usable policy nothing else happens. It then stops when there is no terminal, before a log
/// file exists or a request is made.
fn start(cli: Cli) -> anyhow::Result<i32> {
    // Before anything can start a program: whatever Anvil starts from
    // here on ends when Anvil does.
    anvil_core::job::end_children_with_anvil()?;
    match cli.command {
        Command::Check {
            file: Some(file), ..
        } => {
            let (text, code) = check::draft(&file);
            print!("{text}");
            Ok(code)
        }
        Command::Check {
            log: Some(path), ..
        } => {
            let (text, code) = check::logs(&path);
            print!("{text}");
            Ok(code)
        }
        Command::Check {
            file: None,
            log: None,
        } => {
            let runtime = runtime()?;
            let report = runtime.block_on(check::installed(&policy::system_path()));
            print!("{}", report.render());
            Ok(report.exit_code())
        }
        Command::Setup { output } => {
            if !std::io::stdin().is_tty() {
                anyhow::bail!(setup_refusal());
            }
            let mut system = setup::system::System::new(runtime()?);
            let request = setup::Request {
                system_path: policy::system_path(),
                output,
                cwd: std::env::current_dir()?,
            };
            setup::run(
                std::io::stdin().lock(),
                std::io::stdout().lock(),
                &mut system,
                &request,
            )
        }
        Command::Run { task } => {
            let policy = load_policy(&policy::system_path())?;
            run_under(
                policy,
                &task,
                // A console, not a pipe that is merely named like a terminal:
                // the standard library's test accepts the pipes Git Bash uses.
                std::io::stdin().is_tty(),
                std::io::stdout().is_tty(),
                std::env::current_dir()?,
            )
        }
    }
}

/// Runs a session under a policy that was loaded: the part of `anvil run`
/// after the policy. Without a terminal on both ends it stops here,
/// before the log folder is touched, a log file exists or a request is
/// made.
///
/// # Arguments
///
/// * `policy` - The loaded policy.
/// * `task` - The words of a request given on the command line.
/// * `stdin_is_terminal` - Whether standard input is a console.
/// * `stdout_is_terminal` - Whether standard output is a console.
/// * `cwd` - The project folder.
///
/// # Returns
///
/// The exit code of the session.
///
/// # Errors
///
/// When there is no terminal ([`run_refusal`]), or the session cannot be
/// set up or was stopped by its log.
fn run_under(
    policy: LoadedPolicy,
    task: &[String],
    stdin_is_terminal: bool,
    stdout_is_terminal: bool,
    cwd: std::path::PathBuf,
) -> anyhow::Result<i32> {
    if let Some(reason) = run_refusal(stdin_is_terminal, stdout_is_terminal) {
        anyhow::bail!(reason);
    }
    let wiring = Wiring::new(Arc::new(policy), cwd)?;
    let runtime = runtime()?;
    let first = Some(task.join(" ")).filter(|request| !request.trim().is_empty());
    runtime.block_on(commands::run_session(&wiring, first))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "version = 2\n[model]\nendpoint = \"https://models.internal.example/v1\"\nname = \"m\"\ncontext_window = 65536\n[logs]\ndir = 'C:\\ProgramData\\anvil\\logs'\n";

    #[test]
    fn run_is_refused_without_a_terminal_on_both_ends() {
        assert_eq!(run_refusal(true, true), None);
        for (stdin, stdout, word) in [
            (false, true, "standard input"),
            (true, false, "standard output"),
            (false, false, "standard input"),
        ] {
            let reason = run_refusal(stdin, stdout).expect("refused");
            assert!(reason.contains(word), "{reason}");
            assert!(reason.contains("no session was started"), "{reason}");
        }
    }

    /// A pipe named the way Git Bash names its pseudo terminals is still a
    /// pipe: nobody is there to approve a plan, and the full-screen UI
    /// cannot draw on it. The standard library's terminal test accepts such
    /// a name, so `anvil run` asks the console itself, through `is_tty`.
    #[test]
    fn a_pipe_named_like_a_pseudo_terminal_is_not_a_terminal() {
        use std::io::IsTerminal as _;
        use tokio::net::windows::named_pipe::ServerOptions;
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _entered = runtime.enter();
        let name = format!(r"\\.\pipe\msys-{:016x}-pty7-to-master", std::process::id());
        let _server = ServerOptions::new().create(&name).expect("the pipe");
        let pipe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&name)
            .expect("the pipe opens");
        assert!(
            pipe.is_terminal(),
            "the standard library takes the name for a terminal, which is why it is not used"
        );
        assert!(!pipe.is_tty(), "the console test does not");
        assert!(run_refusal(pipe.is_tty(), true).is_some());
    }

    #[test]
    fn with_a_valid_policy_a_start_without_a_terminal_is_refused_and_writes_no_log() {
        let dir = tempfile::tempdir().expect("dir");
        let logs = dir.path().join("logs");
        let project = dir.path().join("project");
        std::fs::create_dir(&project).expect("mkdir");
        let path = dir.path().join("policy.toml");
        let text = VALID.replace(r"C:\ProgramData\anvil\logs", &logs.display().to_string());
        std::fs::write(&path, text).expect("write");
        for (stdin, stdout) in [(false, true), (true, false), (false, false)] {
            // The reader `anvil run` uses after its ownership check, which a
            // file this test owns cannot pass.
            let policy = policy::load(&path).expect("a valid policy");
            assert_eq!(policy.policy.logs.dir, logs);
            let task = ["add".to_owned(), "a".to_owned(), "flag".to_owned()];
            let error = run_under(policy, &task, stdin, stdout, project.clone())
                .expect_err("no terminal, no session");
            let text = format!("{error:#}");
            assert!(text.contains("needs a terminal"), "{text}");
            assert!(text.contains("no session was started"), "{text}");
            assert!(
                !logs.exists(),
                "the log folder was not created, so no log file exists"
            );
        }
        let untouched: Vec<_> = std::fs::read_dir(&project).expect("read").collect();
        assert!(untouched.is_empty(), "nothing was written into the project");
    }

    /// What `anvil run` says when the policy at a path cannot be used.
    fn refusal(dir: &Path, text: Option<&str>) -> String {
        let path = dir.join("policy.toml");
        match text {
            Some(text) => std::fs::write(&path, text).expect("write"),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
        let error = load_policy(&path).expect_err("Anvil must not start");
        format!("{error:#}")
    }

    #[test]
    fn anvil_does_not_start_without_a_policy_file() {
        let dir = tempfile::tempdir().expect("dir");
        let text = refusal(dir.path(), None);
        assert!(text.starts_with("Anvil does not start:"), "{text}");
        assert!(text.contains("there is no policy file at"), "{text}");
        assert!(text.contains("An administrator installs it"), "{text}");
    }

    #[test]
    fn anvil_does_not_start_with_a_policy_the_user_can_change() {
        let dir = tempfile::tempdir().expect("dir");
        // The file is valid; it is refused because this user owns it.
        let text = refusal(dir.path(), Some(VALID));
        assert!(text.starts_with("Anvil does not start:"), "{text}");
        assert!(text.contains("is not safely owned"), "{text}");
        assert!(text.contains("only Administrators"), "{text}");
    }

    #[tokio::test]
    async fn check_fails_for_a_missing_badly_owned_old_or_unknown_key_policy() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("policy.toml");
        let missing = check::installed(&path).await;
        assert_eq!(missing.exit_code(), 1);
        assert!(missing.render().contains("there is no file at"));

        std::fs::write(&path, VALID).expect("write");
        let owned = check::installed(&path).await;
        assert_eq!(owned.exit_code(), 1, "{}", owned.render());
        assert_eq!(owned.row("ownership").status, check::Status::Fail);
        assert_eq!(owned.row("parse").status, check::Status::Pass);
        assert_eq!(
            owned.row("endpoint").status,
            check::Status::Skip,
            "a policy anyone can change is not acted on"
        );

        for (text, word) in [
            (
                VALID.replace("version = 2", "version = 1"),
                "changed in Anvil 0.2.1",
            ),
            (
                format!("{VALID}[features]\nhooks = true\n"),
                "unknown field",
            ),
        ] {
            std::fs::write(&path, text).expect("write");
            let report = check::installed(&path).await;
            assert_eq!(report.exit_code(), 1);
            let parse = report.row("parse");
            assert_eq!(parse.status, check::Status::Fail);
            assert!(parse.detail.contains(word), "{}", parse.detail);
        }
    }
}
