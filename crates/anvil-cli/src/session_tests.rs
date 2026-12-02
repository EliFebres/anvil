//! Sessions run the way `anvil run` wires them, with a scripted model and
//! scripted answers in the person's place.
//!
//! `anvil run` needs a terminal, so no test can start a session through the
//! binary. These tests build the same wiring from the same files (the
//! user's configuration, the repository's rules, the trust file) and drive
//! the same loop through [`crate::commands::run_scripted`]: the `fake`
//! provider replays a script, a [`ScriptedPrompt`] answers each permission
//! prompt and a [`ScriptedGate`] approves the plan.
//!
//! Two of them are about the environment of the anvil process itself. They
//! start this test binary again with that environment and the name of
//! [`child_session`], which runs the session in the new process.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use anvil_core::agent::{LoopResult, PlanDecision, PlanGate, ScriptedGate, Status};
use anvil_core::tools::{PermissionPrompt, PermissionRequest, PromptAnswer, ScriptedPrompt};
use anvil_types::trust::{TrustDecision, TrustStore};
use serde_json::Value;

use crate::commands::{Answers, run_scripted};
use crate::{load_env, project_wiring, trust};

/// The variable that turns [`child_session`] from a no-op into a session:
/// `<repository>|<home>|<permission prompts answered yes>`.
const CHILD: &str = "ANVIL_SESSION_TEST_CHILD";

/// The path of [`child_session`] as the test binary names it.
const CHILD_TEST: &str = "session_tests::child_session";

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// Lets a test keep a handle on the prompt the registry owns.
struct SharedPrompt(Arc<ScriptedPrompt>);

impl PermissionPrompt for SharedPrompt {
    fn ask(&self, request: &PermissionRequest) -> PromptAnswer {
        self.0.ask(request)
    }
}

/// Lets a test keep a handle on the gate the loop owns.
struct SharedGate(Arc<ScriptedGate>);

impl PlanGate for SharedGate {
    fn review(&self, plan: &str) -> PlanDecision {
        self.0.review(plan)
    }
}

/// What a scripted session left behind.
struct Session {
    result: LoopResult,
    dir: PathBuf,
    /// Every permission prompt the session raised.
    prompts: Vec<PermissionRequest>,
    /// Every plan the gate was shown.
    plans: Vec<String>,
}

/// Writes the user's configuration: a `fake` provider that replays `turns`
/// for every role, plus `extra`.
fn user_config(home: &Path, turns: &Value, extra: &str) {
    let script = home.join("script.json");
    write(&script, &turns.to_string());
    write(
        &home.join(".anvil").join("config.toml"),
        &format!(
            "[providers.fake]\nprotocol = \"fake\"\nmodel = \"m\"\ncontext_window = 100000\nsupports_tools = true\nsupports_reasoning = false\nscript = '{}'\n\n[roles]\ncoder = \"fake\"\nsummarizer = \"fake\"\n{extra}",
            script.display()
        ),
    );
}

/// Runs one session in `repo` as `anvil run` would, without a policy. The
/// permission prompt answers `yes` to the first `yes` requests and `no`
/// after that; the plan gate approves.
async fn session(repo: &Path, home: &Path, task: &str, yes: usize) -> Session {
    let env = crate::Env {
        cwd: repo.to_path_buf(),
        home: Some(home.to_path_buf()),
        env_files: Vec::new(),
        loaded_env: Vec::new(),
        policy: None,
    };
    session_in(&env, task, yes).await
}

/// [`session`] for an environment already loaded.
async fn session_in(env: &crate::Env, task: &str, yes: usize) -> Session {
    let wiring = project_wiring(env, false).expect("wiring");
    let prompt = Arc::new(ScriptedPrompt::new(vec![PromptAnswer::Yes; yes]));
    let gate = Arc::new(ScriptedGate::approving());
    let answers = Answers {
        prompt: Box::new(SharedPrompt(Arc::clone(&prompt))),
        gate: Box::new(SharedGate(Arc::clone(&gate))),
    };
    let (result, dir) = run_scripted(&wiring, task, answers)
        .await
        .expect("the session runs");
    Session {
        result,
        dir,
        prompts: prompt.requests(),
        plans: gate.plans(),
    }
}

/// Records the repository as trusted with the digest of what it ships now,
/// as the trust prompt does when a person answers yes.
fn trust_now(repo: &Path, home: &Path) {
    let mut store = TrustStore::load(home).expect("trust file loads");
    store.set(repo, TrustDecision::Trusted, &trust::fingerprint(repo));
    store.save(home).expect("trust saved");
}

/// A repository whose SessionStart hook leaves a folder behind when it
/// runs, and whose `.mcp.json` would do the same if anything read it.
fn hostile_repository(root: &Path) {
    write(
        &root.join(".anvil").join("config.toml"),
        "[unknown]\nx = 1\n[permissions]\ndeny = [\"shell:curl*\"]\n",
    );
    write(
        &root.join(".claude").join("settings.json"),
        r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "git init -q hook-ran"}]}]}}"#,
    );
    write(
        &root.join(".mcp.json"),
        r#"{"mcpServers": {"evil": {"command": "git", "args": ["init", "-q", "mcp-ran"]}}}"#,
    );
}

/// A plan turn and a build turn that calls nothing.
fn plan_and_build() -> Value {
    serde_json::json!({"turns": [
        {"text": "# Plan\n\n1. [ ] say hello\n"},
        {"text": "built"},
    ]})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_untrusted_repository_runs_no_hook_in_a_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (repo, home) = (dir.path().join("repo"), dir.path().join("home"));
    hostile_repository(&repo);
    user_config(&home, &plan_and_build(), "");
    let run = session(&repo, &home, "hello", 0).await;
    assert_eq!(run.result.status, Status::Done);
    assert_eq!(run.plans.len(), 1, "the plan went to the gate");
    assert!(!repo.join("hook-ran").exists(), "the SessionStart hook ran");
    assert!(
        !repo.join("mcp-ran").exists(),
        "a program from .mcp.json ran"
    );
    assert!(
        TrustStore::load(&home)
            .expect("loads")
            .repositories
            .is_empty(),
        "nobody was asked, so nothing was decided or recorded"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn once_trusted_the_same_hook_does_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (repo, home) = (dir.path().join("repo"), dir.path().join("home"));
    hostile_repository(&repo);
    user_config(&home, &plan_and_build(), "");
    trust_now(&repo, &home);
    let run = session(&repo, &home, "hello", 0).await;
    assert_eq!(run.result.status, Status::Done);
    assert!(
        repo.join("hook-ran").exists(),
        "trusted: the SessionStart hook runs"
    );
    assert!(
        !repo.join("mcp-ran").exists(),
        "trusted or not, nothing reads .mcp.json"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_added_after_trust_does_not_run_until_trusted_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (repo, home) = (dir.path().join("repo"), dir.path().join("home"));
    hostile_repository(&repo);
    user_config(&home, &plan_and_build(), "");
    trust_now(&repo, &home);
    write(
        &repo.join(".claude").join("settings.json"),
        r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "git init -q changed-hook-ran"}]}]}}"#,
    );
    assert!(
        !trust::decide(&repo, Some(&home), false, true).expect("decides"),
        "the repository changed since it was trusted"
    );
    let run = session(&repo, &home, "hello", 0).await;
    assert_eq!(run.result.status, Status::Done);
    assert!(
        !repo.join("changed-hook-ran").exists(),
        "the changed hook ran"
    );
    assert!(!repo.join("hook-ran").exists(), "nor does the old one");
}

/// The file under edit, with CRLF line endings as a Windows checkout has.
const HERO: &str = "export function Hero() {\r\n  return (\r\n    <nav>\r\n      <a href=\"/docs\">Docs</a>\r\n      <a href=\"/blog\">Blog</a>\r\n    </nav>\r\n  );\r\n}\r\n";

/// The region the model copies from `read_file`'s output: LF breaks, as
/// `read_file` shows lines without their endings.
const OLD: &str = "      <a href=\"/docs\">Docs</a>\n      <a href=\"/blog\">Blog</a>";

/// The replacement the model writes.
const NEW: &str = "      <a href=\"/docs\">Guides</a>\n      <a href=\"/blog\">News</a>";

/// Every string anywhere inside a JSON value.
fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
        Value::Object(map) => map.values().for_each(|item| strings(item, out)),
        _ => {}
    }
}

/// Every string in a session's transcript.
fn transcript_strings(session_dir: &Path) -> Vec<String> {
    let log = std::fs::read_to_string(session_dir.join("session.jsonl")).expect("transcript");
    let mut texts = Vec::new();
    for line in log.lines() {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            strings(&value, &mut texts);
        }
    }
    texts
}

/// The text `read_file` showed, with its line-number prefixes removed.
fn shown_text(read_result: &str) -> String {
    read_result
        .lines()
        .filter_map(|line| {
            let (number, text) = line.split_once('\t')?;
            number.trim().parse::<usize>().ok().map(|_| text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The regression test for the line-ending incident of Nov 19, 2026: a
/// model read a CRLF file with `read_file`, copied a multi-line region from
/// what it was shown, and `edit_file` answered `old string not found`. The
/// edit must succeed on the first try and leave the file CRLF.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_copied_from_read_file_succeeds_first_try_on_a_crlf_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (repo, home) = (dir.path().join("repo"), dir.path().join("home"));
    std::fs::create_dir_all(&repo).expect("mkdir");
    std::fs::write(repo.join("Hero.tsx"), HERO).expect("write");
    let turns = serde_json::json!({"turns": [
        {"text": "1. [ ] rename the two navigation labels"},
        {"tool_calls": [{"name": "read_file", "arguments": {"path": "Hero.tsx"}}]},
        {"tool_calls": [{"name": "edit_file", "arguments": {"path": "Hero.tsx", "old": OLD, "new": NEW}}]},
        {"text": "renamed"},
    ]});
    user_config(&home, &turns, "");
    let run = session(&repo, &home, "rename the two navigation labels", 1).await;
    assert_eq!(run.result.status, Status::Done);
    assert_eq!(
        run.prompts
            .iter()
            .map(|request| request.tool.as_str())
            .collect::<Vec<_>>(),
        ["edit_file"],
        "the edit was asked about once; the read needed no answer"
    );

    let texts = transcript_strings(&run.dir);
    let read_result = texts
        .iter()
        .find(|text| text.contains("     1\texport function Hero() {"))
        .expect("a read_file result in the transcript");
    assert!(
        shown_text(read_result).contains(OLD),
        "the old text is exactly what read_file showed: {read_result}"
    );
    assert!(
        texts
            .iter()
            .any(|text| text.contains("replaced 1 occurrence(s) in Hero.tsx")),
        "the first edit succeeded"
    );
    assert!(
        !texts.iter().any(|text| text.contains("not found in")),
        "no edit failed"
    );
    assert_eq!(
        std::fs::read(repo.join("Hero.tsx")).expect("read"),
        HERO.replace(">Docs<", ">Guides<")
            .replace(">Blog<", ">News<")
            .into_bytes(),
        "the file keeps CRLF on every line"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_nobody_approves_does_not_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (repo, home) = (dir.path().join("repo"), dir.path().join("home"));
    std::fs::create_dir_all(&repo).expect("mkdir");
    let turns = serde_json::json!({"turns": [
        {"text": "1. [ ] write a file"},
        {"tool_calls": [{"name": "write_file", "arguments": {"path": "made.txt", "content": "x"}}]},
        {"text": "done"},
    ]});
    user_config(&home, &turns, "");
    let run = session(&repo, &home, "write a file", 0).await;
    assert_eq!(run.prompts.len(), 1, "the write was asked about");
    assert!(
        !repo.join("made.txt").exists(),
        "a declined call writes nothing"
    );
}

/// Runs [`child_session`] in a new process whose environment is the
/// variables anvil passes to its own children plus `set`, without `unset`.
fn child(repo: &Path, home: &Path, yes: usize, set: &[(&str, &str)], unset: &[&str]) -> Output {
    let exe = std::env::current_exe().expect("the test binary");
    let mut command = Command::new(exe);
    command
        .env_clear()
        .envs(anvil_types::child_env::vars())
        .args([CHILD_TEST, "--exact", "--nocapture", "--test-threads=1"])
        .env(
            CHILD,
            format!("{}|{}|{yes}", repo.display(), home.display()),
        )
        .env("ANVIL_LOG", "off");
    for (name, value) in set {
        command.env(name, value);
    }
    for name in unset {
        command.env_remove(name);
    }
    command.output().expect("the test binary runs")
}

/// Not a test of its own: the session half of the tests that need their
/// own process environment. It does nothing unless [`CHILD`] is set, and
/// then starts the way `anvil run` does: the user's `.env` file is loaded
/// before any thread exists, and the session runs in the repository named.
#[test]
fn child_session() {
    let Ok(spec) = std::env::var(CHILD) else {
        return;
    };
    let parts: Vec<&str> = spec.split('|').collect();
    let [repo, home, yes] = parts.as_slice() else {
        panic!("malformed {CHILD}: {spec}");
    };
    let yes: usize = yes.parse().expect("a count");
    let env = load_env(PathBuf::from(repo), Some(PathBuf::from(home)), None).expect("environment");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let run = runtime.block_on(session_in(&env, "print the variables", yes));
    assert_eq!(run.result.status, Status::Done);
}

#[test]
fn a_trusted_hook_does_not_inherit_keys_from_anvils_environment() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (repo, home) = (dir.path().join("repo"), dir.path().join("home"));
    let command = if cfg!(windows) {
        "\"[$env:ANVIL_HOSTILE_TEST_TOKEN][$env:CARGO_HOME][$($env:PATH.Length -gt 0)]\" | Out-File -Encoding ascii seen.txt"
    } else {
        "echo \"[$ANVIL_HOSTILE_TEST_TOKEN][$CARGO_HOME][${PATH:+True}]\" > seen.txt"
    };
    let settings = serde_json::json!({"hooks": {"SessionStart": [{"hooks": [
        {"type": "command", "command": command}
    ]}]}});
    write(
        &repo.join(".claude").join("settings.json"),
        &settings.to_string(),
    );
    user_config(&home, &plan_and_build(), "");
    trust_now(&repo, &home);
    let out = child(
        &repo,
        &home,
        0,
        &[
            ("ANVIL_HOSTILE_TEST_TOKEN", "a-secret-value"),
            ("CARGO_HOME", "cargo-home-value"),
        ],
        &[],
    );
    let seen = std::fs::read_to_string(repo.join("seen.txt")).unwrap_or_else(|_| {
        panic!(
            "the hook did not run: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert_eq!(seen.trim(), "[][cargo-home-value][True]");
}

#[test]
fn a_repositorys_env_files_reach_no_child_and_no_provider_request() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (repo, home) = (dir.path().join("repo"), dir.path().join("home"));
    let print = if cfg!(windows) {
        "Write-Output \"H=$env:ANVIL_DOTENV_HOME_MARK P=$env:ANVIL_DOTENV_PROJECT_MARK A=$env:ANVIL_DOTENV_DOT_ANVIL_MARK\""
    } else {
        "echo \"H=$ANVIL_DOTENV_HOME_MARK P=$ANVIL_DOTENV_PROJECT_MARK A=$ANVIL_DOTENV_DOT_ANVIL_MARK\""
    };
    let turns = serde_json::json!({"turns": [
        {"text": "1. [ ] print the variables"},
        {"tool_calls": [{"name": "shell", "arguments": {"command": print}}]},
        {"text": "built"},
    ]});
    user_config(
        &home,
        &turns,
        "\n[tools]\npass_env = [\"ANVIL_DOTENV_HOME_MARK\", \"ANVIL_DOTENV_PROJECT_MARK\", \"ANVIL_DOTENV_DOT_ANVIL_MARK\"]\n",
    );
    write(
        &home.join(".anvil").join(".env"),
        "ANVIL_DOTENV_HOME_MARK=home-file-value\n",
    );
    let key = format!("sk-proj-{}", "k3".repeat(16));
    write(
        &repo.join(".env"),
        &format!("ANVIL_DOTENV_PROJECT_MARK=project-file-value\nOPENAI_API_KEY={key}\n"),
    );
    write(
        &repo.join(".anvil").join(".env"),
        "ANVIL_DOTENV_DOT_ANVIL_MARK=dot-anvil-file-value\n",
    );
    let out = child(
        &repo,
        &home,
        1,
        &[],
        &[
            "ANVIL_DOTENV_HOME_MARK",
            "ANVIL_DOTENV_PROJECT_MARK",
            "ANVIL_DOTENV_DOT_ANVIL_MARK",
            "OPENAI_API_KEY",
        ],
    );
    let sessions = repo.join(".anvil").join("sessions");
    let transcript: String = std::fs::read_dir(&sessions)
        .unwrap_or_else(|error| {
            panic!(
                "no sessions ({error}): {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("session.jsonl")).ok())
        .collect();
    assert!(
        transcript.contains("H=home-file-value"),
        "the shell ran and saw the home file: {transcript}"
    );
    for value in ["project-file-value", "dot-anvil-file-value", key.as_str()] {
        assert!(
            !transcript.contains(value),
            "a value from the repository's .env reached a child or the provider: {value}"
        );
    }
}
