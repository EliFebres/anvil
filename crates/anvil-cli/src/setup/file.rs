//! The policy file `anvil setup` writes: one function from a [`Policy`] to
//! commented TOML, laid out like `policy.example.toml`.
//!
//! The text is a function of the policy alone, so the same answers always
//! give the same file, and parsing it gives the policy back.

use anvil_types::policy::{Policy, ToolCalls};
use anvil_types::shell::ShellMode;

/// The column comments start at when the key and value are short enough.
const COMMENT_COLUMN: usize = 32;

/// The policy as the text of a policy file.
///
/// # Arguments
///
/// * `policy` - The policy.
///
/// # Returns
///
/// TOML with one comment for each key. A key that is not set is left out,
/// except `api_key_env`, which is shown commented out so the file says
/// that requests carry no key.
pub fn render(policy: &Policy) -> String {
    let model = &policy.model;
    // The wizard writes one model on an OpenAI-compatible server, so these
    // three keys are always set.
    let endpoint = model.endpoint.as_deref().unwrap_or_default();
    let name = model.name.as_deref().unwrap_or_default();
    let context_window = model.context_window.unwrap_or_default();
    let mut out = String::new();
    out.push_str(
        "# Anvil policy, written by `anvil setup`. Install as C:\\ProgramData\\anvil\\policy.toml, owned by Administrators.\n",
    );
    out.push_str("# Validate with: anvil check <file>. Every key is described in docs/SETUP.md.\n");
    line(
        &mut out,
        &format!("version = {}", policy.version),
        "The format of this file. Must be 2.",
    );

    out.push_str("\n[model]\n");
    line(
        &mut out,
        &format!("endpoint = {}", text(endpoint)),
        "The only address Anvil may contact.",
    );
    line(
        &mut out,
        &format!("name = {}", text(name)),
        "The model name as the server expects it.",
    );
    line(
        &mut out,
        &format!("context_window = {context_window}"),
        "The model's context window, in tokens.",
    );
    match &model.api_key_env {
        Some(name) => line(
            &mut out,
            &format!("api_key_env = {}", text(name)),
            "The environment variable that holds the API key.",
        ),
        None => line(
            &mut out,
            "# api_key_env = \"ANVIL_API_KEY\"",
            "Not set: requests carry no key.",
        ),
    }
    let paths = [
        (
            "ca_bundle",
            &model.ca_bundle,
            "Trust only these authorities.",
        ),
        (
            "client_cert",
            &model.client_cert,
            "Mutual TLS: the certificate.",
        ),
        (
            "client_key",
            &model.client_key,
            "Mutual TLS: its private key.",
        ),
    ];
    for (key, path, comment) in paths {
        if let Some(path) = path {
            line(
                &mut out,
                &format!("{key} = {}", text(&path.display().to_string())),
                comment,
            );
        }
    }
    if let Some(proxy) = &model.proxy {
        line(
            &mut out,
            &format!("proxy = {}", text(proxy)),
            "Send every request through it.",
        );
    }
    if model.tool_calls == ToolCalls::Text {
        line(
            &mut out,
            "tool_calls = \"text\"",
            "For a model that writes its tool calls as plain text.",
        );
    }

    out.push_str("\n[logs]\n");
    line(
        &mut out,
        &format!("dir = {}", text(&policy.logs.dir.display().to_string())),
        "One log for each session is written here.",
    );

    out.push_str("\n[approvals]\n");
    line(
        &mut out,
        &format!("edits = \"{}\"", policy.approvals.edits.as_str()),
        "\"each\": ask before every file change. \"plan\": only if the plan did not name the file.",
    );
    line(
        &mut out,
        &format!("commands = \"{}\"", policy.approvals.commands.as_str()),
        "\"each\": ask before every command. \"plan\": only if the plan did not name the command.",
    );

    out.push_str("\n[shell]\n");
    line(
        &mut out,
        &format!("mode = \"{}\"", policy.shell.mode.as_str()),
        match policy.shell.mode {
            ShellMode::Off => "Anvil runs no commands.",
            ShellMode::Allowlist => "Anvil runs only the commands `allow` lists.",
        },
    );
    if policy.shell.allow.is_empty() {
        line(&mut out, "allow = []", "No command is allowed.");
    } else {
        line(
            &mut out,
            "allow = [",
            "A command runs only when it starts with exactly these words.",
        );
        for pattern in &policy.shell.allow {
            out.push_str(&format!("    {},\n", text(pattern)));
        }
        out.push_str("]\n");
    }

    out.push_str("\n[files]\n");
    line(
        &mut out,
        &format!("deny = {}", list(&policy.files.deny)),
        "Extra files never read, matched like .gitignore lines.",
    );

    out.push_str("\n[limits]\n");
    line(
        &mut out,
        &format!("session_tokens = {}", policy.limits.session_tokens),
        "A session stops after this many tokens.",
    );

    out.push_str("\n[redaction]\n");
    let patterns: Vec<String> = policy
        .redaction
        .patterns
        .iter()
        .map(|pattern| {
            format!(
                "{{ kind = {}, regex = {} }}",
                text(&pattern.kind),
                text(&pattern.regex)
            )
        })
        .collect();
    line(
        &mut out,
        &format!("patterns = [{}]", patterns.join(", ")),
        "Extra shapes to redact, besides the built-in ones.",
    );
    out
}

/// Appends `key = value`, padded to the comment column, and its comment.
fn line(out: &mut String, assignment: &str, comment: &str) {
    out.push_str(&format!(
        "{assignment:<width$}# {comment}\n",
        width = COMMENT_COLUMN.max(assignment.chars().count() + 2)
    ));
}

/// A TOML string: in double quotes when it needs no escape; in single
/// quotes (a literal string) when only a backslash or a double quote
/// stands in the way, so a Windows path reads as it is typed; otherwise a
/// basic string with escapes.
fn text(value: &str) -> String {
    let control = value.chars().any(char::is_control);
    if !control && !value.contains(['"', '\\']) {
        return format!("\"{value}\"");
    }
    if !control && !value.contains('\'') {
        return format!("'{value}'");
    }
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04X}", u32::from(ch))),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// A TOML array of strings on one line.
fn list(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|value| text(value)).collect();
    format!("[{}]", items.join(", "))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use anvil_types::policy::{
        ApprovalMode, ApprovalsPolicy, FilesPolicy, LimitsPolicy, LogsPolicy, ModelPolicy,
        RedactionPattern, RedactionPolicy, ShellPolicy, parse,
    };

    use super::*;

    /// The smallest policy: every optional key at its default.
    fn plain() -> Policy {
        Policy {
            version: 2,
            model: ModelPolicy::openai_compatible(
                "https://models.internal.example/v1",
                "qwen3-coder-next",
                65_536,
            ),
            logs: LogsPolicy {
                dir: PathBuf::from(r"C:\ProgramData\anvil\logs"),
            },
            approvals: ApprovalsPolicy::default(),
            shell: ShellPolicy::default(),
            files: FilesPolicy::default(),
            limits: LimitsPolicy::default(),
            redaction: RedactionPolicy::default(),
        }
    }

    /// A policy with every key set, and text that needs escaping.
    fn full() -> Policy {
        let mut policy = plain();
        policy.model.api_key_env = Some("ANVIL_API_KEY".to_owned());
        policy.model.name = Some("it's \"quoted\"\\model".to_owned());
        policy.model.ca_bundle = Some(PathBuf::from(r"C:\ProgramData\anvil\ca.pem"));
        policy.model.client_cert = Some(PathBuf::from(r"C:\ProgramData\anvil\o'brien.pem"));
        policy.model.client_key = Some(PathBuf::from(r"C:\ProgramData\anvil\client.key"));
        policy.model.proxy = Some("http://proxy.internal.example:8080".to_owned());
        policy.model.tool_calls = ToolCalls::Text;
        policy.logs.dir = PathBuf::from(r"\\logs01.internal.example\anvil$\sessions");
        policy.approvals = ApprovalsPolicy {
            edits: ApprovalMode::Plan,
            commands: ApprovalMode::Plan,
        };
        policy.shell = ShellPolicy {
            mode: ShellMode::Allowlist,
            allow: crate::setup::lists::allow_list(&[0, 1, 2, 3]),
            rules: Vec::new(),
        };
        policy.files.deny = vec!["*.kdbx".to_owned(), "private/**".to_owned()];
        policy.limits.session_tokens = 500_000;
        policy.redaction.patterns = vec![RedactionPattern {
            kind: "employee-id".to_owned(),
            regex: r"E[0-9]{6}\b".to_owned(),
        }];
        policy
    }

    #[test]
    fn the_written_file_parses_back_to_the_same_policy() {
        for policy in [plain(), full()] {
            let written = render(&policy);
            let read = parse(&written, Path::new("policy.toml"))
                .unwrap_or_else(|error| panic!("{error}\n{written}"));
            assert_eq!(read, policy, "{written}");
            assert_eq!(
                render(&read),
                written,
                "the text is a function of the policy"
            );
        }
    }

    #[test]
    fn every_key_line_carries_a_comment() {
        let written = render(&full());
        for line in written.lines() {
            let is_key = line.contains(" = ") && !line.starts_with("    ");
            if is_key {
                let after = line.trim_start_matches('#');
                assert!(after.contains("# "), "no comment on: {line}");
            }
        }
        assert!(
            render(&plain()).contains("# api_key_env = \"ANVIL_API_KEY\""),
            "a policy without a key says so"
        );
    }
}
