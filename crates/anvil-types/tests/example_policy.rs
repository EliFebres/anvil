//! `policy.example.toml` at the repository root is a policy an
//! administrator can copy: it parses, it sets the careful choices, and
//! every command in it, commented or not, is a valid pattern that names no
//! subcommand which downloads or installs. A build or test command can
//! still download the dependencies the project declares.

use std::path::{Path, PathBuf};

use anvil_types::policy::{ApprovalMode, parse};
use anvil_types::shell::{CommandPattern, ShellMode, program_name, split_command};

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
fn the_foundry_example_parses_allows_two_microsoft_hosts_and_comments_every_key() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../policy.foundry.example.toml");
    let text = std::fs::read_to_string(&path).expect("policy.foundry.example.toml is readable");
    let policy = parse(&text, &path).expect("the Foundry example is a valid policy");
    assert_eq!(
        policy.model.addresses(),
        [
            "my-foundry-resource.services.ai.azure.com:443",
            "my-foundry-resource.openai.azure.com:443"
        ]
    );
    assert_eq!(policy.approvals.edits, ApprovalMode::Each);
    assert_eq!(policy.approvals.commands, ApprovalMode::Each);
    for line in text.lines().filter(|line| line.contains(" = ")) {
        assert!(
            line.trim_start_matches('#').contains('#'),
            "the line has no comment: {line}"
        );
    }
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
        "extra_roots",
        "client_cert",
        "client_key",
        "proxy",
        "tool_calls",
        "dir",
        "edits",
        "commands",
        "mode",
        "allow",
        "program",
        "refuse_flags",
        "allow_flags",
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
fn every_command_list_in_the_example_is_valid_and_names_no_fetch_or_install() {
    let text = example_text();
    let commands = listed_commands(&text);
    for ready_made in [
        "cargo test *",
        "cargo fmt --check *",
        "npm.cmd test *",
        "dotnet test *",
    ] {
        assert!(
            commands.iter().any(|command| command == ready_made),
            "the ready-made lists hold `{ready_made}`: {commands:?}"
        );
    }
    for command in &commands {
        let pattern =
            CommandPattern::parse(command).unwrap_or_else(|error| panic!("`{command}`: {error}"));
        assert_eq!(
            pattern.fetches_or_installs(),
            None,
            "`{command}` names a subcommand that downloads or installs"
        );
        let words = split_command(command.trim_end_matches(" *")).expect("splits");
        assert!(
            !["npx", "pnpx", "bunx", "uvx", "pipx"].contains(&program_name(&words[0]).as_str()),
            "`{command}` runs a package it may first download"
        );
    }
}
