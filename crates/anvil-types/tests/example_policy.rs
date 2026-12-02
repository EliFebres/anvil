//! `policy.example.toml` at the repository root is a policy an
//! administrator can copy: it parses, it sets the careful choices, and no
//! command list in it, commented or not, downloads or installs anything.

use std::path::{Path, PathBuf};

use anvil_types::policy::{ApprovalMode, parse};
use anvil_types::shell::{CommandPattern, ShellMode, network_or_install, split_command};

/// The example file's path.
fn example_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../policy.example.toml")
}

/// The example file's text.
fn example_text() -> String {
    std::fs::read_to_string(example_path()).expect("policy.example.toml is readable")
}

/// Every quoted command pattern in the file's `allow` list, commented
/// lines included: the lines that are a quoted string followed by a comma.
fn listed_commands(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.trim().trim_start_matches('#').trim())
        .filter_map(|line| line.strip_prefix('"')?.strip_suffix("\","))
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_example_policy_parses_and_makes_the_careful_choices() {
    let text = example_text();
    assert!(
        text.lines().count() < 60,
        "the example is {} lines; keep it under 60",
        text.lines().count()
    );
    let policy = parse(&text, &example_path()).expect("the example is a valid policy");
    assert_eq!(policy.approvals.edits, ApprovalMode::Each);
    assert_eq!(policy.approvals.commands, ApprovalMode::Each);
    assert_eq!(policy.shell.mode, ShellMode::Allowlist);
    for wanted in [
        "git status *",
        "git diff *",
        "git log *",
        "git show *",
        "python -m pytest *",
        "ruff check *",
    ] {
        assert!(
            policy.shell.allow.iter().any(|pattern| pattern == wanted),
            "`{wanted}` is on the example's allowlist"
        );
    }
    assert!(
        text.contains("mode = \"off\""),
        "a comment says how to turn commands off"
    );
}

#[test]
fn the_example_policy_names_every_key_with_a_comment() {
    let text = example_text();
    for key in [
        "version",
        "endpoint",
        "name",
        "context_window",
        "api_key_env",
        "ca_bundle",
        "client_cert",
        "client_key",
        "proxy",
        "tool_calls",
        "dir",
        "edits",
        "commands",
        "mode",
        "allow",
        "deny",
        "session_tokens",
        "patterns",
    ] {
        let line = text
            .lines()
            .find(|line| {
                line.trim_start_matches('#')
                    .trim_start()
                    .starts_with(&format!("{key} = "))
            })
            .unwrap_or_else(|| panic!("the example has no line for `{key}`"));
        let after_key = line.trim_start_matches('#');
        assert!(
            after_key.contains('#'),
            "the line for `{key}` has no comment: {line}"
        );
    }
}

#[test]
fn no_command_list_in_the_example_downloads_or_installs() {
    let text = example_text();
    let commands = listed_commands(&text);
    for ready_made in [
        "cargo test *",
        "cargo fmt --check *",
        "npm test *",
        "dotnet test *",
    ] {
        assert!(
            commands.iter().any(|command| command == ready_made),
            "the ready-made lists hold `{ready_made}`: {commands:?}"
        );
    }
    for command in &commands {
        CommandPattern::parse(command).unwrap_or_else(|error| panic!("`{command}`: {error}"));
        let words = split_command(command.trim_end_matches(" *")).expect("splits");
        assert_eq!(
            network_or_install(&words),
            None,
            "`{command}` fetches from the network or installs software"
        );
        assert!(
            !words.iter().any(|word| word == "npx") || words.iter().any(|w| w == "--no-install"),
            "`{command}`: npx downloads a package that is not installed unless --no-install is given"
        );
    }
}
