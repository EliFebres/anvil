//! Tests of `anvil setup`: scripted answers over a fake machine, and the
//! real machine where a test can reach it.

use std::collections::VecDeque;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use anvil_core::provider::models::ServedModel;
use anvil_types::policy::model::Auth;
use anvil_types::policy::{ApprovalMode, DEFAULT_SESSION_TOKENS, Policy};
use anvil_types::shell::ShellMode;

use super::system::System;
use super::*;

/// A machine that answers from a script and records what was asked of it.
struct Fake {
    /// Whether any key variable counts as set.
    key_set: bool,
    /// What each probe answers, in order; the last one repeats.
    probes: VecDeque<Result<Probed, String>>,
    /// Every probe: the address and the key variable.
    probed: Vec<(String, Option<String>)>,
    /// What each log folder test answers, in order; then `Ok`.
    folders: VecDeque<Result<(), String>>,
    /// Every folder tested.
    tested: Vec<PathBuf>,
    /// Whether the Azure CLI counts as installed.
    azure_cli: bool,
    /// Whether the terminal is elevated.
    elevated: bool,
    /// What an installation answers after writing the file.
    install: Result<(), String>,
    /// Every path installed to.
    installed: Vec<PathBuf>,
}

impl Fake {
    /// A machine whose endpoint serves `models` at the address asked.
    fn serving(models: &[(&str, Option<u32>)]) -> Self {
        let models = models
            .iter()
            .map(|(id, context_window)| ServedModel {
                id: (*id).to_owned(),
                context_window: *context_window,
            })
            .collect();
        Self {
            key_set: false,
            probes: VecDeque::from([Ok(Probed {
                endpoint: String::new(),
                models,
            })]),
            probed: Vec::new(),
            folders: VecDeque::new(),
            tested: Vec::new(),
            azure_cli: true,
            elevated: false,
            install: Ok(()),
            installed: Vec::new(),
        }
    }
}

impl World for Fake {
    fn key_is_set(&self, _env: &str) -> bool {
        self.key_set
    }

    fn probe(&mut self, endpoint: &str, key_env: Option<&str>) -> Result<Probed, String> {
        self.probed
            .push((endpoint.to_owned(), key_env.map(str::to_owned)));
        let answer = if self.probes.len() > 1 {
            self.probes.pop_front()
        } else {
            self.probes.front().cloned()
        };
        answer.expect("a scripted probe").map(|mut probed| {
            // An empty address stands for "the address that was asked".
            if probed.endpoint.is_empty() {
                probed.endpoint = endpoint.to_owned();
            }
            probed
        })
    }

    fn azure_cli_installed(&self) -> bool {
        self.azure_cli
    }

    fn test_log_folder(&mut self, dir: &Path) -> Result<(), String> {
        self.tested.push(dir.to_path_buf());
        self.folders.pop_front().unwrap_or(Ok(()))
    }

    fn is_elevated(&mut self) -> bool {
        self.elevated
    }

    fn install(&mut self, path: &Path, text: &str) -> Result<(), String> {
        self.installed.push(path.to_path_buf());
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
        self.install.clone()
    }
}

/// A folder to work in, with the place a session would read its policy
/// from and the current folder inside it.
struct Place {
    dir: tempfile::TempDir,
    request: Request,
}

impl Place {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).expect("mkdir");
        let request = Request {
            system_path: dir.path().join("system").join("policy.toml"),
            output: None,
            cwd,
        };
        Self { dir, request }
    }

    /// The file a run that is not elevated writes.
    fn written(&self) -> PathBuf {
        self.request.cwd.join("policy.toml")
    }

    /// Every file under the folder, relative to it, sorted.
    fn files(&self) -> Vec<String> {
        let mut found = Vec::new();
        let mut pending = vec![self.dir.path().to_path_buf()];
        while let Some(next) = pending.pop() {
            for entry in std::fs::read_dir(&next).expect("list").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let relative = path.strip_prefix(self.dir.path()).expect("inside");
                    found.push(relative.display().to_string().replace('\\', "/"));
                }
            }
        }
        found.sort();
        found
    }

    /// Text with this folder's path replaced, so it can be compared.
    fn stable(&self, text: &str) -> String {
        text.replace(&self.dir.path().display().to_string(), "<DIR>")
    }
}

/// Runs the wizard for a server the organization hosts: Enter at the
/// first question, then one answer per line.
fn wizard(
    answers: &[&str],
    world: &mut dyn World,
    request: &Request,
) -> (anyhow::Result<i32>, String) {
    let mut all = vec![""];
    all.extend_from_slice(answers);
    wizard_from_the_start(&all, world, request)
}

/// Runs the wizard over one answer per line, the first question included,
/// and returns its result and everything it printed.
fn wizard_from_the_start(
    answers: &[&str],
    world: &mut dyn World,
    request: &Request,
) -> (anyhow::Result<i32>, String) {
    let mut input = answers.join("\n");
    input.push('\n');
    let mut out = Vec::new();
    let result = run(Cursor::new(input), &mut out, world, request);
    (
        result,
        String::from_utf8(out).expect("the wizard prints text"),
    )
}

/// The policy in a written file, which must pass the validation of
/// `anvil check <file>`.
fn checked(path: &Path) -> Policy {
    let (shown, code) = crate::check::draft(path);
    assert_eq!(code, 0, "{shown}");
    anvil_types::policy::load(path).expect("loads").policy
}

/// Enter at every question of a run whose endpoint reports the context
/// window: thirteen questions.
const ALL_DEFAULTS: [&str; 13] = [""; 13];

#[test]
fn pressing_enter_throughout_yields_the_safest_policy() {
    let place = Place::new();
    let mut world = Fake::serving(&[("qwen3-coder-next", Some(65_536))]);
    let (result, shown) = wizard(&ALL_DEFAULTS, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    let policy = checked(&place.written());
    assert_eq!(policy.approvals.edits, ApprovalMode::Each);
    assert_eq!(policy.approvals.commands, ApprovalMode::Each);
    assert_eq!(policy.shell.mode, ShellMode::Allowlist);
    assert_eq!(
        policy.shell.allow,
        ["git status *", "git diff *", "git log *", "git show *"],
        "read-only git and nothing else"
    );
    assert_eq!(
        policy.model.endpoint.as_deref(),
        Some("http://127.0.0.1:8000/v1")
    );
    assert_eq!(policy.model.name.as_deref(), Some("qwen3-coder-next"));
    assert_eq!(policy.model.context_window, Some(65_536));
    assert_eq!(policy.model.api_key_env.as_deref(), Some("ANVIL_API_KEY"));
    assert_eq!(policy.logs.dir, PathBuf::from(r"C:\ProgramData\anvil\logs"));
    assert!(policy.files.deny.is_empty());
    assert_eq!(policy.limits.session_tokens, DEFAULT_SESSION_TOKENS);
    assert!(policy.redaction.patterns.is_empty());
    assert_eq!(
        world.probed,
        [(
            "http://127.0.0.1:8000/v1".to_owned(),
            Some("ANVIL_API_KEY".to_owned())
        )],
        "the key question comes before the endpoint is asked"
    );
    assert_eq!(world.tested, [PathBuf::from(r"C:\ProgramData\anvil\logs")]);
}

/// The answers of the scripted run the snapshots hold.
const SCRIPTED: [&str; 14] = [
    "https://models.internal.example",
    "yes",
    "MODEL_KEY",
    "2",
    "48000",
    r"D:\anvil\logs",
    "no",
    "plan",
    "on",
    "1, 2",
    "plan",
    "*.kdbx, private/**",
    "500000",
    "yes",
];

#[test]
fn scripted_answers_produce_exactly_the_expected_file_and_it_passes_check() {
    let place = Place::new();
    let mut world = Fake::serving(&[("small", Some(8_192)), ("qwen3-coder-next", None)]);
    world.probes = VecDeque::from([Ok(Probed {
        endpoint: "https://models.internal.example/v1".to_owned(),
        models: world.probes[0].clone().expect("models").models,
    })]);
    let (result, shown) = wizard(&SCRIPTED, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    let written = std::fs::read_to_string(place.written()).expect("written");
    insta::assert_snapshot!("scripted_policy_file", written);
    insta::assert_snapshot!("scripted_dialog", place.stable(&shown));
    let policy = checked(&place.written());
    assert_eq!(
        file::render(&policy),
        written,
        "the file is its policy's text"
    );
    assert!(world.tested.is_empty(), "the folder test was declined");

    let again = Place::new();
    let mut world = Fake::serving(&[("small", Some(8_192)), ("qwen3-coder-next", None)]);
    world.probes[0] = Ok(Probed {
        endpoint: "https://models.internal.example/v1".to_owned(),
        models: world.probes[0].clone().expect("models").models,
    });
    wizard(&SCRIPTED, &mut world, &again.request)
        .0
        .expect("runs");
    assert_eq!(
        std::fs::read_to_string(again.written()).expect("written"),
        written,
        "the same answers give the same file"
    );
}

#[test]
fn an_unreachable_endpoint_offers_three_choices_and_each_works() {
    let served = || {
        Ok(Probed {
            endpoint: String::new(),
            models: vec![ServedModel {
                id: "m".to_owned(),
                context_window: Some(4_096),
            }],
        })
    };
    let refused = || Err("connection refused".to_owned());

    // 1: try again.
    let place = Place::new();
    let mut world = Fake::serving(&[]);
    world.probes = VecDeque::from([refused(), served()]);
    let mut answers = vec!["", "", "", "1"];
    answers.extend([""; 10]);
    let (result, shown) = wizard(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert!(
        shown.contains("The endpoint did not list its models: connection refused"),
        "{shown}"
    );
    for choice in [
        "1. try again",
        "2. type another address",
        "3. continue and type the model name by hand",
    ] {
        assert!(shown.contains(choice), "{choice}: {shown}");
    }
    assert_eq!(world.probed.len(), 2);
    assert_eq!(world.probed[0], world.probed[1], "the same address again");
    assert_eq!(checked(&place.written()).model.name.as_deref(), Some("m"));

    // 2: type another address.
    let place = Place::new();
    let mut world = Fake::serving(&[]);
    world.probes = VecDeque::from([refused(), served()]);
    let mut answers = vec!["", "", "", "2", "https://other.internal.example/v1"];
    answers.extend([""; 10]);
    let (result, shown) = wizard(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert_eq!(world.probed[1].0, "https://other.internal.example/v1");
    assert_eq!(
        checked(&place.written()).model.endpoint.as_deref(),
        Some("https://other.internal.example/v1")
    );

    // 3: continue and type the model name by hand.
    let place = Place::new();
    let mut world = Fake::serving(&[]);
    world.probes = VecDeque::from([refused()]);
    let mut answers = vec!["", "", "", "3", "hand-typed-model", "16000"];
    answers.extend([""; 9]);
    let (result, shown) = wizard(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert_eq!(world.probed.len(), 1, "no further request is made");
    let policy = checked(&place.written());
    assert_eq!(policy.model.name.as_deref(), Some("hand-typed-model"));
    assert_eq!(policy.model.context_window, Some(16_000));
    assert_eq!(
        policy.model.endpoint.as_deref(),
        Some("http://127.0.0.1:8000/v1")
    );
}

#[test]
fn an_invalid_answer_at_each_step_is_asked_again_with_the_reason() {
    let place = Place::new();
    let mut world = Fake::serving(&[("m", None)]);
    world.folders = VecDeque::from([Err("access is denied".to_owned())]);
    let answers = [
        // Step 1: not a URL, then plain http to another machine.
        "models.internal.example",
        "http://models.internal.example/v1",
        "https://models.internal.example/v1",
        // Step 2: the question, then a key typed where a name belongs.
        "maybe",
        "yes",
        "sk-not-a-name",
        "MODEL_KEY",
        // Step 3: a number off the list, then a context window of zero.
        "5",
        "1",
        "0",
        "8192",
        // Step 4: a relative folder, a folder that takes no file.
        r"logs\anvil",
        r"D:\denied",
        "perhaps",
        "yes",
        r"D:\anvil\logs",
        "yes",
        // Step 5.
        "always",
        "each",
        // Step 6.
        "sometimes",
        "on",
        "2, 9",
        "2",
        "never",
        "each",
        // Step 7: an absolute path, then a pattern that climbs.
        r"C:\secrets",
        "../outside/**",
        "none",
        // Step 8.
        "0",
        "many",
        "1000000",
        // Step 9.
        "ok",
        "yes",
    ];
    let (result, shown) = wizard(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    for reason in [
        "must start with https:// or http://",
        "plain http is accepted only for this machine",
        "answer yes or no",
        "type the name of the variable, never the key",
        "type a number from 1 to 1",
        "type a whole number greater than 0",
        "type an absolute path",
        r"D:\denied did not take a file: access is denied",
        "type each or plan",
        "type on or off",
        "type numbers from 1 to 4 separated by commas, or none",
        "is an absolute path; a pattern is relative to the project root",
        "holds `.` or `..`",
    ] {
        assert!(shown.contains(reason), "{reason}:\n{shown}");
    }
    assert_eq!(
        shown.matches("Not accepted:").count(),
        18,
        "one reason for each refused answer:\n{shown}"
    );
    let policy = checked(&place.written());
    assert_eq!(policy.model.api_key_env.as_deref(), Some("MODEL_KEY"));
    assert_eq!(policy.logs.dir, PathBuf::from(r"D:\anvil\logs"));
    assert_eq!(policy.limits.session_tokens, 1_000_000);
    assert!(policy.shell.allow.contains(&"cargo test *".to_owned()));
}

#[test]
fn commands_can_be_turned_off_and_a_key_declined() {
    let place = Place::new();
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    let answers = ["", "no", "", "", "", "plan", "off", "", "", ""];
    let (result, shown) = wizard(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    let policy = checked(&place.written());
    assert_eq!(policy.shell.mode, ShellMode::Off);
    assert!(policy.shell.allow.is_empty());
    assert_eq!(policy.approvals.edits, ApprovalMode::Plan);
    assert_eq!(policy.approvals.commands, ApprovalMode::Each);
    assert_eq!(policy.model.api_key_env, None);
    assert_eq!(world.probed[0].1, None, "no key variable, no key");
    assert!(shown.contains("run no commands"), "{shown}");
}

#[test]
fn not_elevated_writes_only_where_asked_and_prints_the_install_commands() {
    let place = Place::new();
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    let (result, shown) = wizard(&ALL_DEFAULTS, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert_eq!(place.files(), ["work/policy.toml"], "one file, where asked");
    assert!(world.installed.is_empty(), "nothing was installed");
    let commands = install_commands(&place.written(), &place.request.system_path);
    assert_eq!(commands.len(), 9);
    assert!(commands[0].starts_with("New-Item -ItemType Directory -Force "));
    assert!(commands[1].starts_with("Copy-Item -LiteralPath "));
    for (command, step) in commands[2..8].iter().zip(system::icacls_steps(
        place.request.system_path.parent().expect("parent"),
        &place.request.system_path,
    )) {
        assert!(command.starts_with("icacls.exe "), "{command}");
        for argument in step {
            assert!(command.contains(&argument), "{argument} in {command}");
        }
    }
    assert_eq!(commands[8], "anvil check");
    for command in &commands {
        assert!(
            shown.contains(&format!("    {command}\n")),
            "{command}:\n{shown}"
        );
    }
    assert!(shown.contains("Nothing is installed yet"), "{shown}");

    // `--output` writes there and installs nothing, elevated or not.
    let place = Place::new();
    let mut request = place.request.clone();
    request.output = Some(place.dir.path().join("draft.toml"));
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    world.elevated = true;
    let (result, shown) = wizard(&ALL_DEFAULTS, &mut world, &request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert_eq!(place.files(), ["draft.toml"]);
    assert!(world.installed.is_empty());
    assert!(shown.contains("Copy-Item -LiteralPath "), "{shown}");
}

#[test]
fn the_install_commands_quote_what_powershell_would_read() {
    let commands = install_commands(
        Path::new(r"C:\Users\it's me\policy.toml"),
        Path::new(r"C:\ProgramData\anvil\policy.toml"),
    );
    assert_eq!(
        commands,
        [
            r"New-Item -ItemType Directory -Force 'C:\ProgramData\anvil'",
            r"Copy-Item -LiteralPath 'C:\Users\it''s me\policy.toml' -Destination 'C:\ProgramData\anvil\policy.toml'",
            r"icacls.exe 'C:\ProgramData\anvil' /setowner '*S-1-5-32-544'",
            r"icacls.exe 'C:\ProgramData\anvil\policy.toml' /setowner '*S-1-5-32-544'",
            r"icacls.exe 'C:\ProgramData\anvil' /reset",
            r"icacls.exe 'C:\ProgramData\anvil\policy.toml' /reset",
            r"icacls.exe 'C:\ProgramData\anvil' /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX'",
            r"icacls.exe 'C:\ProgramData\anvil\policy.toml' /inheritance:r /grant:r '*S-1-5-32-544:F' '*S-1-5-18:F' '*S-1-5-32-545:RX'",
            "anvil check",
        ]
    );
}

#[test]
fn an_existing_policy_is_never_replaced_without_showing_the_differences_and_asking() {
    let old = "version = 2\n[model]\nendpoint = \"https://old.internal.example/v1\"\nname = \"old-model\"\ncontext_window = 1000\n[logs]\ndir = 'D:\\old'\n";

    // At the place asked for, the answer `no` leaves the file as it was.
    let place = Place::new();
    std::fs::write(place.written(), old).expect("write");
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    let (result, shown) = wizard(&ALL_DEFAULTS, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 1, "Enter is `no`:\n{shown}");
    assert_eq!(std::fs::read_to_string(place.written()).expect("read"), old);
    assert!(shown.contains("A valid policy is at"), "{shown}");
    assert!(shown.contains("Differences, line by line"), "{shown}");
    assert!(shown.contains("-name = \"old-model\""), "{shown}");
    assert!(shown.contains("+name = \"m\""), "{shown}");
    assert!(
        shown.contains("is unchanged. Nothing was written."),
        "{shown}"
    );

    // `yes` replaces it.
    let mut answers = ALL_DEFAULTS.to_vec();
    answers[12] = "yes";
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    let (result, shown) = wizard(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert_eq!(checked(&place.written()).model.name.as_deref(), Some("m"));

    // The same text again is not a replacement: no differences, no risk.
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    let (result, shown) = wizard(&ALL_DEFAULTS, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert!(
        shown.contains("holds exactly this policy already"),
        "{shown}"
    );

    // Elevated, the installed policy is the one protected.
    let place = Place::new();
    std::fs::create_dir_all(place.request.system_path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&place.request.system_path, old).expect("write");
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    world.elevated = true;
    let (result, shown) = wizard(&ALL_DEFAULTS, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 1, "{shown}");
    assert!(world.installed.is_empty(), "nothing was installed");
    assert_eq!(
        std::fs::read_to_string(&place.request.system_path).expect("read"),
        old
    );
    assert!(shown.contains("-name = \"old-model\""), "{shown}");
    assert_eq!(
        place.files(),
        ["system/policy.toml"],
        "and nothing else was written"
    );
}

#[test]
fn an_invalid_installed_policy_is_described_in_the_review_and_setup_still_works() {
    let place = Place::new();
    std::fs::create_dir_all(place.request.system_path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&place.request.system_path, "version = 1\n[network]\n").expect("write");
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    let (result, shown) = wizard(&ALL_DEFAULTS, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert!(
        shown.contains("The file there now cannot be used:"),
        "{shown}"
    );
    assert!(shown.contains("is in an old format"), "{shown}");
    assert_eq!(
        std::fs::read_to_string(&place.request.system_path).expect("read"),
        "version = 1\n[network]\n",
        "not elevated: the installed file is not touched"
    );
    checked(&place.written());
}

#[test]
fn elevated_installs_at_the_fixed_path_and_reports_the_ownership_check() {
    let place = Place::new();
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    world.elevated = true;
    let (result, shown) = wizard(&ALL_DEFAULTS, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert_eq!(
        world.installed,
        std::slice::from_ref(&place.request.system_path)
    );
    assert_eq!(place.files(), ["system/policy.toml"]);
    assert!(shown.contains("The ownership check passes"), "{shown}");
    checked(&place.request.system_path);

    let place = Place::new();
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    world.elevated = true;
    world.install = Err("the folder is owned by someone else".to_owned());
    let (result, shown) = wizard(&ALL_DEFAULTS, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 1, "{shown}");
    assert!(
        shown
            .contains("The policy is not installed correctly: the folder is owned by someone else"),
        "{shown}"
    );
}

#[test]
fn declining_at_the_end_or_running_out_of_answers_writes_nothing() {
    let place = Place::new();
    let mut world = Fake::serving(&[("m", Some(4_096))]);
    let mut answers = ALL_DEFAULTS.to_vec();
    answers[12] = "no";
    let (result, shown) = wizard(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 1, "{shown}");
    assert!(shown.contains("Nothing was written."), "{shown}");
    assert!(place.files().is_empty());

    let (result, _) = wizard(&ALL_DEFAULTS[..5], &mut world, &place.request);
    let error = result.expect_err("the answers ran out");
    assert!(format!("{error}").contains("the input ended"), "{error}");
    assert!(place.files().is_empty());
}

/// The key the real machine finds in every variable in the test below.
const SECRET: &str = "sk-wizard-secret-0123456789abcdef";

/// An environment in which every variable holds [`SECRET`].
fn secret_env(_name: &str) -> Option<String> {
    Some(SECRET.to_owned())
}

/// The real probe, with the key set and a server that echoes it back in
/// its error: the key is sent to the endpoint, and its value appears
/// neither in what the wizard prints nor in the file it writes.
#[test]
fn the_key_value_never_appears_in_the_output_or_the_file() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server_runtime = tokio::runtime::Runtime::new().expect("runtime");
    let server = server_runtime.block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_string(format!("the key Bearer {SECRET} is not valid")),
            )
            .mount(&server)
            .await;
        server
    });
    let mut place = Place::new();
    // The real system decides elevation; naming the output makes the run
    // write the same file on an elevated runner and on a desk.
    place.request.output = Some(place.written());
    let mut world = System::with_env(tokio::runtime::Runtime::new().expect("runtime"), secret_env);
    let endpoint = server.uri();
    let logs = place.dir.path().join("logs").display().to_string();
    let answers = [
        endpoint.as_str(),
        "yes",
        "",
        "3",
        "hand-typed-model",
        "",
        logs.as_str(),
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "yes",
    ];
    let (result, shown) = wizard(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    let written = std::fs::read_to_string(place.written()).expect("written");
    assert!(!shown.contains(SECRET), "the key was printed:\n{shown}");
    assert!(!written.contains(SECRET), "the key was stored:\n{written}");
    assert!(
        shown.contains("ANVIL_API_KEY is set in this terminal"),
        "{shown}"
    );
    assert!(
        shown.contains("[redacted]"),
        "the echoed key is redacted:\n{shown}"
    );
    assert!(
        written.contains("api_key_env = \"ANVIL_API_KEY\""),
        "{written}"
    );
    let requests = server_runtime
        .block_on(server.received_requests())
        .expect("recorded");
    assert_eq!(requests.len(), 2, "/models, then /v1/models");
    for request in &requests {
        let sent = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok());
        assert_eq!(sent, Some(format!("Bearer {SECRET}").as_str()));
    }
}

#[test]
fn the_real_machine_reports_whether_a_key_variable_is_set_without_its_value() {
    let world = System::with_env(tokio::runtime::Runtime::new().expect("runtime"), |name| {
        (name == "SET_VARIABLE").then(|| "  value ".to_owned())
    });
    assert!(world.key_is_set("SET_VARIABLE"));
    assert!(!world.key_is_set("OTHER_VARIABLE"));
    let blank = System::with_env(tokio::runtime::Runtime::new().expect("runtime"), |_| {
        Some("   ".to_owned())
    });
    assert!(!blank.key_is_set("SET_VARIABLE"), "blank is not a key");
}

/// Enter at each of the nine questions that follow the model steps.
const REST_DEFAULTS: [&str; 9] = [""; 9];

#[test]
fn the_foundry_path_writes_a_policy_that_passes_check_and_contacts_nothing() {
    let place = Place::new();
    let mut world = Fake::serving(&[]);
    let mut answers = vec![
        "2",
        "Contoso-AI",
        "",
        "claude-planner",
        "",
        "",
        "",
        "gpt-executor",
        "",
        "",
    ];
    answers.extend(REST_DEFAULTS);
    let (result, shown) = wizard_from_the_start(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert!(world.probed.is_empty(), "nothing is asked of any address");
    let written = std::fs::read_to_string(place.written()).expect("written");
    insta::assert_snapshot!("foundry_policy_file", written);
    insta::assert_snapshot!("foundry_dialog", place.stable(&shown));
    let policy = checked(&place.written());
    assert_eq!(file::render(&policy), written);
    assert_eq!(policy.model.auth, Some(Auth::Entra));
    assert_eq!(policy.model.api_key_env, None, "no key exists");
    assert_eq!(policy.model.azure_cli, None);
    assert_eq!(
        policy.model.addresses(),
        [
            "contoso-ai.services.ai.azure.com:443",
            "contoso-ai.openai.azure.com:443"
        ]
    );
    assert_eq!(policy.approvals.edits, ApprovalMode::Each);
    assert_eq!(policy.approvals.commands, ApprovalMode::Each);
}

#[test]
fn a_foundry_answer_that_cannot_be_used_is_asked_again_with_the_reason() {
    let place = Place::new();
    let mut world = Fake::serving(&[]);
    let mut answers = vec![
        "3",
        "2",
        "contoso.evil.example",
        "contoso",
        "password",
        "key",
        "not a name",
        "FOUNDRY_KEY",
        "",
        "gpt",
        "gemini",
        "openai",
        "0",
        "64000",
        "no",
    ];
    answers.extend(REST_DEFAULTS);
    let (result, shown) = wizard_from_the_start(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    for reason in [
        "type 1 or 2",
        "is not a Foundry resource name",
        "type entra or key",
        "never the key",
        "a deployment name is needed",
        "type claude or openai",
        "type a whole number greater than 0",
    ] {
        assert!(shown.contains(reason), "{reason}\n{shown}");
    }
    let policy = checked(&place.written());
    assert_eq!(policy.model.auth, Some(Auth::ApiKey));
    assert_eq!(policy.model.api_key_env.as_deref(), Some("FOUNDRY_KEY"));
    assert_eq!(policy.model.planner, policy.model.executor);
    assert_eq!(
        policy.model.addresses(),
        ["contoso.openai.azure.com:443"],
        "one route in use, one address"
    );
    assert!(world.probed.is_empty());
}

#[test]
fn foundry_sign_in_takes_the_path_of_an_azure_cli_that_is_installed_elsewhere() {
    let place = Place::new();
    let mut world = Fake::serving(&[]);
    world.azure_cli = false;
    let mut answers = vec![
        "2",
        "contoso",
        "entra",
        "az.cmd",
        r"D:\tools\azure\powershell.exe",
        r"D:\tools\azure\az.cmd",
        "claude",
        "",
        "",
        "no",
    ];
    answers.extend(REST_DEFAULTS);
    let (result, shown) = wizard_from_the_start(&answers, &mut world, &place.request);
    assert_eq!(result.expect("runs"), 0, "{shown}");
    assert_eq!(
        shown
            .matches("Not accepted: type the absolute path of the file az.cmd")
            .count(),
        2,
        "{shown}"
    );
    let policy = checked(&place.written());
    assert_eq!(
        policy.model.azure_cli,
        Some(PathBuf::from(r"D:\tools\azure\az.cmd"))
    );
}
