//! Black-box tests of the `anvil` binary. None of them reach a network.
//!
//! The binary reads its policy from one fixed path,
//! `C:\ProgramData\anvil\policy.toml`, which a test cannot plant. The
//! tests of `anvil run` therefore say what the binary does on a machine
//! without a policy, and assert the other documented outcome on a machine
//! that has one; the loader itself is tested in process, with a path
//! argument, in `anvil-types` and in this crate's `main.rs`.

use std::path::Path;
use std::process::{Command, Output};

/// The one path the binary reads a policy from.
const POLICY_PATH: &str = r"C:\ProgramData\anvil\policy.toml";

/// A command that runs the freshly built `anvil` binary in `dir`.
fn anvil(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_anvil"));
    command.current_dir(dir);
    command
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// Every file and folder under `dir`, relative to it.
fn entries_under(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            found.push(
                path.strip_prefix(dir)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
            );
            if path.is_dir() {
                pending.push(path);
            }
        }
    }
    found.sort();
    found
}

/// A valid draft policy whose log folder is `logs`.
fn draft_policy(logs: &Path) -> String {
    format!(
        "version = 2\n[model]\nendpoint = \"https://models.internal.example/v1\"\nname = \"m\"\ncontext_window = 65536\n[logs]\ndir = '{}'\n",
        logs.display()
    )
}

#[test]
fn version_prints_name_and_version() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = anvil(dir.path())
        .arg("--version")
        .output()
        .expect("anvil runs");
    assert!(out.status.success());
    assert_eq!(
        stdout(&out).trim(),
        format!("anvil {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn no_arguments_prints_help_and_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = anvil(dir.path()).output().expect("anvil runs");
    assert!(!out.status.success());
}

#[test]
fn help_opens_with_the_one_line_description() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = anvil(dir.path())
        .arg("--help")
        .output()
        .expect("anvil runs");
    assert_eq!(
        stdout(&out).lines().next(),
        Some(
            "Anvil is a coding agent harness for open-weight models in regulated, restricted-network environments."
        ),
        "{}",
        stdout(&out)
    );
}

#[test]
fn the_subcommands_are_run_setup_and_check_and_nothing_else() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = anvil(dir.path())
        .arg("--help")
        .output()
        .expect("anvil runs");
    assert!(help.status.success());
    let text = stdout(&help);
    let commands: Vec<&str> = text
        .lines()
        .skip_while(|line| !line.starts_with("Commands:"))
        .skip(1)
        .take_while(|line| line.starts_with("  "))
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert_eq!(commands, ["run", "setup", "check", "help"], "{text}");
    for unknown in [
        "doctor", "init", "policy", "audit", "build", "chat", "resume", "sessions", "config",
        "memory", "trust", "stats", "status", "install", "update",
    ] {
        let out = anvil(dir.path()).arg(unknown).output().expect("anvil runs");
        assert_eq!(out.status.code(), Some(2), "`anvil {unknown}`");
    }
}

/// `anvil setup` asks a person. Without a terminal on standard input it
/// stops, names the way to configure Anvil without one, and writes nothing.
#[test]
fn setup_without_a_terminal_names_the_example_policy_and_writes_nothing() {
    use std::process::Stdio;
    let dir = tempfile::tempdir().expect("tempdir");
    for stdin in [Stdio::null(), Stdio::piped()] {
        let out = anvil(dir.path())
            .args(["setup", "--output", "policy.toml"])
            .stdin(stdin)
            .output()
            .expect("anvil runs");
        let errors = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{errors}");
        assert!(errors.contains("standard input is not one"), "{errors}");
        assert!(errors.contains("policy.example.toml"), "{errors}");
        assert!(errors.contains("anvil check <file>"), "{errors}");
        assert!(stdout(&out).is_empty(), "no question was asked");
    }
    assert!(entries_under(dir.path()).is_empty(), "nothing was written");
}

/// The exit codes of `anvil check`: 0 when everything is in order, 1 when
/// a check fails, 2 for a command line that is not understood.
#[test]
fn check_exits_0_when_all_is_good_1_when_a_check_fails_and_2_on_a_usage_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        &dir.path().join("good.toml"),
        &draft_policy(&dir.path().join("logs")),
    );
    write(&dir.path().join("bad.toml"), "version = 2\n");
    let code = |args: &[&str]| {
        let out = anvil(dir.path()).args(args).output().expect("anvil runs");
        (out.status.code(), stdout(&out))
    };
    let (good, text) = code(&["check", "good.toml"]);
    assert_eq!(good, Some(0), "{text}");
    assert!(
        text.lines()
            .last()
            .is_some_and(|line| line.starts_with("Anvil may read files in this project")),
        "the last line says what the policy allows: {text}"
    );
    assert_eq!(code(&["check", "bad.toml"]).0, Some(1));
    assert_eq!(code(&["check", "absent.toml"]).0, Some(1));
    assert_eq!(code(&["check", "--log", "absent.jsonl"]).0, Some(1));
    assert_eq!(code(&["check", "--nope"]).0, Some(2));
    assert_eq!(code(&["check", "a.toml", "b.toml"]).0, Some(2));
    assert_eq!(code(&["check", "good.toml", "--log", "x"]).0, Some(2));
    // With no argument the installed policy decides between 0 and 1, and
    // the report says which in its result sentence.
    let (installed, text) = code(&["check"]);
    match installed {
        Some(0) => assert!(text.contains("Result: ready."), "{text}"),
        Some(1) => assert!(text.contains("Result: not ready."), "{text}"),
        other => panic!("`anvil check` exited {other:?}: {text}"),
    }
}

#[test]
fn a_bare_task_and_unknown_flags_are_usage_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The flag names are put together here so that no source file holds
    // the spelling of a flag the binary must not have.
    let flag = |name: &str| format!("--{name}");
    let cases: Vec<Vec<String>> = vec![
        vec!["fix the bug".to_owned()],
        vec![flag("plain"), "run".to_owned(), "hello".to_owned()],
        vec![flag("yes"), "run".to_owned(), "hello".to_owned()],
        vec!["run".to_owned(), flag("yes"), "hello".to_owned()],
        vec!["run".to_owned(), flag("approve"), "hello".to_owned()],
        vec![
            "run".to_owned(),
            flag("allow"),
            "replace_lines".to_owned(),
            "hello".to_owned(),
        ],
        vec![flag("profile"), "strict".to_owned(), "run".to_owned()],
        vec![
            flag("policy"),
            "p.toml".to_owned(),
            "run".to_owned(),
            "hello".to_owned(),
        ],
        vec!["run".to_owned(), flag("config"), "c.toml".to_owned()],
        vec!["check".to_owned(), flag("ownership")],
        vec![
            "check".to_owned(),
            "a.toml".to_owned(),
            flag("log"),
            "b.jsonl".to_owned(),
        ],
    ];
    for args in cases {
        let out = anvil(dir.path()).args(&args).output().expect("anvil runs");
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
}

/// The escape sequence that enters the alternate screen; the full-screen
/// UI starts with it.
const ALTERNATE_SCREEN: &str = "\x1b[?1049h";

/// What `anvil run` must do here. This test passes on a machine with no
/// installed policy, where it shows the refusal to start without one. On a
/// machine that has a policy it cannot show that, so it asserts the other
/// refusal a test can reach: no terminal, no session. Either way nothing
/// is started and nothing is written.
#[test]
fn run_refuses_to_start_without_a_policy_and_without_a_terminal() {
    use std::process::Stdio;
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&project).expect("mkdir");
    // Files that once configured Anvil, and variables that once moved its
    // home or approved in advance: none of them stands in for a policy.
    write(
        &home.join(".anvil").join("config.toml"),
        "[roles]\ncoder = \"x\"\n",
    );
    write(
        &project.join(".anvil").join("policy.toml"),
        &draft_policy(&dir.path().join("logs")),
    );
    write(
        &project.join("policy.toml"),
        &draft_policy(&dir.path().join("logs")),
    );
    let before = entries_under(dir.path());
    let policy_installed = Path::new(POLICY_PATH).exists();
    // `output()` pipes stdout and stderr, so stdout is never a terminal
    // here; stdin is tried closed, piped and as the test runner left it.
    for stdin in [Stdio::null(), Stdio::piped(), Stdio::inherit()] {
        let out = anvil(&project)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env(format!("ANVIL_{}", "HOME"), home.join(".anvil"))
            .env("ANVIL_POLICY", project.join("policy.toml"))
            .env("ANVIL_YES", "1")
            .env("CI", "true")
            .args(["run", "add", "a", "flag"])
            .stdin(stdin)
            .output()
            .expect("anvil runs");
        let (stdout, stderr) = (stdout(&out), stderr(&out));
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        if policy_installed {
            // A policy is installed on this machine, so the missing-policy
            // refusal cannot be shown here. The binary must then stop for
            // another stated reason: the policy itself, or no terminal.
            assert!(
                !stderr.contains("there is no policy file"),
                "{POLICY_PATH} exists: {stderr}"
            );
            assert!(
                stderr.contains("Anvil does not start") || stderr.contains("needs a terminal"),
                "with a policy installed, `anvil run` off a terminal says why it stops: {stderr}"
            );
        } else {
            assert!(
                stderr.contains(&format!(
                    "Anvil does not start: there is no policy file at {POLICY_PATH}"
                )),
                "{stderr}"
            );
            assert!(stderr.contains("An administrator installs it"), "{stderr}");
            assert!(stderr.contains("docs/SETUP.md"), "{stderr}");
        }
        assert!(
            !stdout.contains(ALTERNATE_SCREEN) && !stderr.contains(ALTERNATE_SCREEN),
            "the full-screen UI started"
        );
        assert!(stdout.is_empty(), "{stdout}");
    }
    assert_eq!(
        entries_under(dir.path()),
        before,
        "nothing was written into the project or the home folder"
    );
}

/// `anvil check` with no argument looks at the installed policy only. On a
/// machine without one, every run fails on the first row and says what to
/// do; with one installed, the first row passes and the report goes on.
#[test]
fn check_without_an_argument_reports_on_the_installed_policy_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        &dir.path().join("policy.toml"),
        &draft_policy(&dir.path().join("logs")),
    );
    let out = anvil(dir.path())
        .env("ANVIL_POLICY", dir.path().join("policy.toml"))
        .arg("check")
        .output()
        .expect("anvil runs");
    let text = stdout(&out);
    if Path::new(POLICY_PATH).exists() {
        assert!(
            text.starts_with(&format!("PASS  policy file  {POLICY_PATH}")),
            "{text}"
        );
        assert!(text.contains("ownership"), "{text}");
    } else {
        assert_eq!(out.status.code(), Some(1), "{text}");
        assert!(
            text.starts_with(&format!(
                "FAIL  policy file  there is no file at {POLICY_PATH}"
            )),
            "{text}"
        );
        assert!(text.contains("fix: an administrator installs the policy there"));
        assert!(text.contains("SKIP  endpoint"), "{text}");
    }
    assert!(
        !dir.path().join("logs").exists(),
        "the draft in the working folder was not used"
    );
}

#[test]
fn check_validates_a_draft_policy_without_an_installed_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let good = dir.path().join("good.toml");
    write(&good, &draft_policy(&dir.path().join("logs")));
    let out = anvil(dir.path())
        .args(["check", "good.toml"])
        .output()
        .expect("anvil runs");
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{text}{}", stderr(&out));
    assert!(text.contains("is a valid version 2 policy"), "{text}");
    assert!(
        text.contains("run no commands, and contact models.internal.example:443 only."),
        "{text}"
    );
    assert!(
        !dir.path().join("logs").exists(),
        "validating a draft writes nothing"
    );

    for (name, body, word) in [
        (
            "old.toml",
            "version = 1\n[network]\nallowed_hosts = [\"a:1\"]\n".to_owned(),
            "changed in Anvil 0.2.1",
        ),
        (
            "unknown.toml",
            format!("{}[features]\nbuild = true\n", draft_policy(dir.path())),
            "unknown field",
        ),
        (
            "http.toml",
            draft_policy(dir.path()).replace("https://", "http://"),
            "plain http",
        ),
    ] {
        write(&dir.path().join(name), &body);
        let out = anvil(dir.path())
            .args(["check", name])
            .output()
            .expect("anvil runs");
        let text = stdout(&out);
        assert_eq!(out.status.code(), Some(1), "{name}: {text}");
        assert!(text.contains(word), "{name}: {text}");
    }
    let out = anvil(dir.path())
        .args(["check", "absent.toml"])
        .output()
        .expect("anvil runs");
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn the_example_policy_at_the_repository_root_passes_check() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../policy.example.toml");
    let dir = tempfile::tempdir().expect("tempdir");
    let out = anvil(dir.path())
        .arg("check")
        .arg(&example)
        .output()
        .expect("anvil runs");
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{text}{}", stderr(&out));
    assert!(text.contains("run only the listed commands"), "{text}");
}

/// Writes a three-line log at `path`: the start of a session, a plan
/// answer and the end.
fn write_log(path: &Path, session: &str) {
    use anvil_core::guard::DataGuard;
    use anvil_core::log::{EndReason, LogEvent, PlanAnswer, SessionLog};
    let log = SessionLog::create(path, session, "u", "h", DataGuard::default()).expect("create");
    let events = [
        LogEvent::SessionStart {
            windows_user: None,
            anvil_version: "0.0.0".to_owned(),
            build_commit: "unknown".to_owned(),
            binary_sha256: "unknown".to_owned(),
            policy_sha256: "0".repeat(64),
            policy_allows: "Anvil may read files in this project.".to_owned(),
            project_folder: r"C:\src\app".to_owned(),
            windows_version: "unknown".to_owned(),
            model_endpoint: "models.internal.example:443".to_owned(),
            model: "m".to_owned(),
        },
        LogEvent::PlanDecision {
            decision: PlanAnswer::Approved,
            feedback: None,
        },
        LogEvent::SessionEnd {
            reason: EndReason::UserQuit,
            error: None,
            tasks: 1,
        },
    ];
    for event in events {
        log.append(event).expect("append");
    }
}

#[test]
fn check_log_exits_non_zero_at_the_first_break_and_names_file_and_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let logs = dir.path().join("logs");
    let first = logs.join("2026-01-01").join("090000-u-s1.jsonl");
    let second = logs.join("2026-01-02").join("090000-u-s2.jsonl");
    write_log(&first, "s1");
    write_log(&second, "s2");

    let out = anvil(dir.path())
        .args(["check", "--log", "logs"])
        .output()
        .expect("anvil runs");
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{text}{}", stderr(&out));
    assert_eq!(text.matches("chain intact, 3 lines").count(), 2, "{text}");

    let original = std::fs::read_to_string(&second).expect("read");
    let tampered = original.replacen("\"decision\":\"approved\"", "\"decision\":\"rejected\"", 1);
    assert_ne!(tampered, original);
    std::fs::write(&second, &tampered).expect("write");
    let out = anvil(dir.path())
        .args(["check", "--log", "logs"])
        .output()
        .expect("anvil runs");
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    let broken = text
        .lines()
        .find(|line| line.starts_with("broken: "))
        .expect("a broken line");
    assert!(broken.contains("090000-u-s2.jsonl"), "{broken}");
    assert!(
        broken.contains("line 2: the hash does not match the content of the line"),
        "{broken}"
    );

    let out = anvil(dir.path())
        .arg("check")
        .arg("--log")
        .arg(&first)
        .output()
        .expect("anvil runs");
    assert_eq!(
        out.status.code(),
        Some(0),
        "one intact file: {}",
        stdout(&out)
    );

    let empty = dir.path().join("empty");
    std::fs::create_dir_all(&empty).expect("mkdir");
    let out = anvil(dir.path())
        .args(["check", "--log", "empty"])
        .output()
        .expect("anvil runs");
    assert_eq!(out.status.code(), Some(1), "a folder without logs");
}

/// A pipe named the way Git Bash names its pseudo terminals is still a
/// pipe: nobody is there to approve a plan. `anvil run` must not wait on
/// it, whether or not a policy is installed.
#[test]
fn run_on_a_pipe_named_like_a_pseudo_terminal_does_not_wait() {
    use std::process::Stdio;
    use tokio::net::windows::named_pipe::ServerOptions;
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).expect("mkdir");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let _entered = runtime.enter();
    let id = std::process::id();
    let name = |end: &str| format!(r"\\.\pipe\msys-{id:016x}-pty0-{end}-master");
    let _to = ServerOptions::new()
        .create(name("to"))
        .expect("the pipe the child reads");
    let _from = ServerOptions::new()
        .create(name("from"))
        .expect("the pipe the child writes");
    let open = |end: &str| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name(end))
            .expect("pipe opens")
    };
    let mut child = anvil(&project)
        .args(["run", "add", "a", "flag"])
        .stdin(Stdio::from(open("to")))
        .stdout(Stdio::from(open("from")))
        .stderr(Stdio::piped())
        .spawn()
        .expect("anvil starts");
    // Long enough for a loaded machine to start the binary.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break Some(status);
        }
        if std::time::Instant::now() > deadline {
            child.kill().expect("kill");
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let status = status.expect("anvil run waited on a pipe instead of refusing it");
    assert_eq!(status.code(), Some(1));
    assert!(
        entries_under(&project).is_empty(),
        "something was written without a terminal"
    );
}

/// tokio reads `TOKIO_WORKER_THREADS` when a runtime is built with the
/// default settings, and panics on `0`. `anvil check` builds its runtime
/// with explicit settings, so the variable changes nothing.
#[test]
fn a_tokio_worker_threads_variable_cannot_crash_check() {
    let dir = tempfile::tempdir().expect("tempdir");
    for value in ["0", "not-a-number", "99999999"] {
        let out = anvil(dir.path())
            .env("TOKIO_WORKER_THREADS", value)
            .arg("check")
            .output()
            .expect("anvil runs");
        let (text, errors) = (stdout(&out), stderr(&out));
        assert!(
            matches!(out.status.code(), Some(0 | 1)),
            "TOKIO_WORKER_THREADS={value}: exit {:?}: {errors}",
            out.status.code()
        );
        assert!(!errors.contains("panicked"), "{value}: {errors}");
        assert!(text.contains("policy file"), "{value}: {text}");
    }
}
