//! The documents a reviewer acts on stay true to the code.
//!
//! `docs/SECURITY_TESTS.md` names the test behind every security claim, and
//! `docs/SETUP.md` lists every key of the policy file with its default.
//! Both drift silently when a test is renamed or a key is added, so these
//! tests read the documents and compare them with the source tree and the
//! policy schema.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use common::{rust_files, strip};

/// The document that lists every policy key.
const SETUP_DOC: &str = "docs/SETUP.md";

/// The fewest tests `docs/SECURITY_TESTS.md` may name: the number it names
/// today. A table whose header changed would otherwise pass with none.
const MIN_NAMED_TESTS: usize = 50;

/// The fewest defaults the schema must yield: the number of keys that have
/// one today.
const MIN_DEFAULTS: usize = 7;

/// The repository root, two levels above this crate.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Reads a document under the repository root.
fn read_doc(relative: &str) -> String {
    std::fs::read_to_string(repo_root().join(relative))
        .unwrap_or_else(|err| panic!("cannot read {relative}: {err}"))
}

/// The cells of one Markdown table row, trimmed, without the outer pipes.
fn cells(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    inner
        .split('|')
        .map(|cell| cell.trim().to_owned())
        .collect()
}

/// Every backticked span in `text`.
fn backticked(text: &str) -> Vec<String> {
    text.split('`')
        .enumerate()
        .filter(|(index, _)| index % 2 == 1)
        .map(|(_, span)| span.to_owned())
        .collect()
}

/// The cells of column `column` in every Markdown table whose header row
/// holds that column name, separator rows left out.
fn column(document: &str, column: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut index = None;
    for line in document.lines() {
        if !line.trim_start().starts_with('|') {
            index = None;
            continue;
        }
        let row = cells(line);
        if row
            .iter()
            .all(|cell| cell.chars().all(|c| c == '-' || c == ':'))
        {
            continue;
        }
        match index {
            None => index = row.iter().position(|cell| cell == column),
            Some(at) => found.extend(row.get(at).cloned()),
        }
    }
    found
}

/// The names of the test functions in one source file.
///
/// A function counts as a test only when its own attributes (others may
/// stand between) include `#[test]` or `#[tokio::test]`. Comments and
/// string literals are blanked first, so a name inside them never counts.
fn test_functions(text: &str) -> BTreeSet<String> {
    let code = strip(text, false);
    let pattern = regex::Regex::new(r"\bfn\s+([a-z_][a-z0-9_]*)").expect("pattern compiles");
    let mut found = BTreeSet::new();
    for capture in pattern.captures_iter(&code) {
        let Some(whole) = capture.get(0) else {
            continue;
        };
        let mut head = code[..whole.start()].trim_end();
        for keyword in ["async", "unsafe", "const", "pub(crate)", "pub"] {
            head = head.strip_suffix(keyword).unwrap_or(head).trim_end();
        }
        let mut attributes = Vec::new();
        while head.ends_with(']') {
            let mut depth = 0usize;
            let Some(open) = head.char_indices().rev().find_map(|(at, c)| {
                match c {
                    ']' => depth += 1,
                    '[' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(at);
                        }
                    }
                    _ => {}
                }
                None
            }) else {
                break;
            };
            let Some(hash) = head[..open].strip_suffix('#') else {
                break;
            };
            // The attribute's text from the original, where strings are kept.
            attributes.push(flat(&text[open..head.len()]));
            head = hash.trim_end();
        }
        let is_test = attributes
            .iter()
            .any(|attribute| attribute == "[test]" || attribute.starts_with("[tokio::test"));
        if is_test {
            found.insert(capture[1].to_owned());
        }
    }
    found
}

/// `text` without white space.
fn flat(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The test functions of every source file in the workspace.
fn defined_tests() -> BTreeSet<String> {
    let mut files = Vec::new();
    rust_files(&repo_root().join("crates"), &mut files);
    let mut tests = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read source");
        tests.extend(test_functions(&text));
    }
    tests
}

#[test]
fn every_test_named_in_security_tests_exists() {
    let document = read_doc("docs/SECURITY_TESTS.md");
    let named: BTreeSet<String> = column(&document, "test")
        .iter()
        .flat_map(|cell| backticked(cell))
        .filter(|span| {
            span.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
        .collect();
    assert!(
        named.len() >= MIN_NAMED_TESTS,
        "docs/SECURITY_TESTS.md names only {} tests in its `test` columns; is the table header still `test`?",
        named.len()
    );
    let defined = defined_tests();
    let missing: Vec<&String> = named
        .iter()
        .filter(|name| !defined.contains(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "docs/SECURITY_TESTS.md names tests that do not exist as #[test] or #[tokio::test] functions: {missing:?}"
    );

    let tests = column(&document, "test");
    let wheres = column(&document, "where");
    assert_eq!(tests.len(), wheres.len(), "every row has a `where` cell");
    let mut misplaced = Vec::new();
    for (test_cell, where_cell) in tests.iter().zip(&wheres) {
        let mut in_row = BTreeSet::new();
        for file in backticked(where_cell) {
            if let Ok(text) = std::fs::read_to_string(repo_root().join(&file)) {
                in_row.extend(test_functions(&text));
            }
        }
        for name in backticked(test_cell) {
            if !in_row.contains(&name) {
                misplaced.push(name);
            }
        }
    }
    assert!(
        misplaced.is_empty(),
        "docs/SECURITY_TESTS.md names tests that are not test functions in the files of their `where` column: {misplaced:?}"
    );
}

#[test]
fn a_name_in_a_comment_or_a_string_or_on_a_helper_is_not_a_test() {
    let source = r##"
// fn commented_out_test() {}
/* #[test]
fn in_a_block_comment() {} */
const S: &str = "#[test] fn in_a_string() {}";
const R: &str = r#"#[test] fn in_a_raw_string() {}"#;
fn a_helper() {}
#[test]
fn a_real_test() {}
#[tokio::test]
async fn an_async_test() {}
#[test]
#[ignore = "slow"]
fn an_ignored_test() {}
#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread")]
pub async fn a_test_with_arguments() {}
"##;
    let tests = test_functions(source);
    assert_eq!(
        tests.into_iter().collect::<Vec<_>>(),
        vec![
            "a_real_test".to_owned(),
            "a_test_with_arguments".to_owned(),
            "an_async_test".to_owned(),
            "an_ignored_test".to_owned(),
        ]
    );
}

/// A policy file that sets every key of the schema.
const EVERY_KEY: &str = r#"
version = 2

[model]
endpoint = "https://models.internal.example/v1"
name = "m"
context_window = 65536
api_key_env = "ANVIL_API_KEY"
ca_bundle = 'C:\pki\ca.pem'
client_cert = 'C:\pki\me.pem'
client_key = 'C:\pki\me.key'
proxy = "http://proxy.internal.example:8080"
tool_calls = "text"
[logs]

dir = 'C:\ProgramData\anvil\logs'

[approvals]
edits = "each"
commands = "each"

[shell]
mode = "allowlist"
allow = ["cargo test *"]

[[shell.rules]]
program = "node"
refuse_flags = ["--inspect"]
allow_flags = ["-p"]

[files]
deny = ["**/*.kdbx"]

[limits]
session_tokens = 1

[redaction]
patterns = [{ kind = "employee-id", regex = 'E[0-9]{6}' }]
"#;

/// A Foundry policy, for the keys an OpenAI-compatible policy cannot set
/// at the same time.
const EVERY_FOUNDRY_KEY: &str = r#"
version = 2

[model]
provider = "azure-foundry"
resource = "contoso"
auth = "entra"
azure_cli = 'C:\cli\az.cmd'
extra_roots = 'C:\pki\roots.pem'

[model.planner]
api = "anthropic"
deployment = "planner"
context_window = 200000

[model.executor]
api = "openai"
deployment = "executor"
context_window = 128000

[logs]
dir = 'C:\ProgramData\anvil\logs'
"#;

/// The smallest policy the schema accepts: every other key takes the
/// default the code applies.
const MINIMAL: &str = "version = 2\n[model]\nendpoint = \"https://h.example/v1\"\nname = \"m\"\ncontext_window = 1\n[logs]\ndir = 'C:\\logs'\n";

/// The keys [`MINIMAL`] gives, which therefore have no default.
const REQUIRED: [&str; 5] = [
    "version",
    "[model] endpoint",
    "[model] name",
    "[model] context_window",
    "[logs] dir",
];

/// The keys of a serialized policy, as the document writes them: `version`
/// and `[table] key`.
fn schema_keys(value: &toml::Value, table: &str, into: &mut BTreeSet<String>) {
    let Some(entries) = value.as_table() else {
        return;
    };
    for (key, child) in entries {
        if child.is_table() {
            let nested = if table.is_empty() {
                key.clone()
            } else {
                format!("{table}.{key}")
            };
            schema_keys(child, &nested, into);
        } else if table.is_empty() {
            into.insert(key.clone());
        } else {
            into.insert(format!("[{table}] {key}"));
        }
    }
}

/// The keys the document's key table lists. A cell such as
/// `` `[network] client_cert`, `client_key` `` names two keys of one table.
fn guide_keys(document: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for cell in column(document, "key") {
        let mut table = String::new();
        for span in backticked(&cell) {
            match span
                .strip_prefix('[')
                .and_then(|rest| rest.split_once("] "))
            {
                Some((name, key)) => {
                    table = name.to_owned();
                    keys.insert(format!("[{table}] {key}"));
                }
                None if table.is_empty() => {
                    keys.insert(span);
                }
                None => {
                    keys.insert(format!("[{table}] {span}"));
                }
            }
        }
    }
    keys
}

/// The document's `default` cell for each key its key table lists.
fn guide_defaults(document: &str) -> std::collections::BTreeMap<String, String> {
    let mut defaults = std::collections::BTreeMap::new();
    for (key_cell, default_cell) in column(document, "key")
        .into_iter()
        .zip(column(document, "default"))
    {
        let mut table = String::new();
        for span in backticked(&key_cell) {
            let key = match span
                .strip_prefix('[')
                .and_then(|rest| rest.split_once("] "))
            {
                Some((name, key)) => {
                    table = name.to_owned();
                    format!("[{table}] {key}")
                }
                None if table.is_empty() => span,
                None => format!("[{table}] {span}"),
            };
            defaults.insert(key, default_cell.clone());
        }
    }
    defaults
}

/// Each key's default as the document must spell it: a scalar as its TOML
/// literal in backticks, an empty list as `none` or `any`. Keys a default
/// leaves unset are not in the serialized value and are left to the reader.
fn spelled_defaults(
    value: &toml::Value,
    table: &str,
    into: &mut std::collections::BTreeMap<String, Vec<String>>,
) {
    let Some(entries) = value.as_table() else {
        return;
    };
    for (key, child) in entries {
        let name = if table.is_empty() {
            key.clone()
        } else {
            format!("[{table}] {key}")
        };
        let spellings = match child {
            toml::Value::Table(_) => {
                let nested = if table.is_empty() {
                    key.clone()
                } else {
                    format!("{table}.{key}")
                };
                spelled_defaults(child, &nested, into);
                continue;
            }
            toml::Value::Array(items) if items.is_empty() => {
                vec!["none".to_owned(), "any".to_owned()]
            }
            toml::Value::Array(_) => continue,
            scalar => vec![format!("`{scalar}`")],
        };
        into.insert(name, spellings);
    }
}

#[test]
fn the_setup_document_states_each_policy_default_the_schema_applies() {
    // Nothing here restates a default by hand: they come from the schema.
    let policy = anvil_types::policy::parse(MINIMAL, Path::new("minimal.toml"))
        .expect("a minimal policy is valid");
    let value = toml::Value::try_from(&policy).expect("a policy serializes");
    let mut expected = std::collections::BTreeMap::new();
    spelled_defaults(&value, "", &mut expected);
    for given in REQUIRED {
        expected.remove(given);
    }
    assert!(
        expected.len() >= MIN_DEFAULTS,
        "only {} defaults were derived from the schema",
        expected.len()
    );
    let listed = guide_defaults(&read_doc(SETUP_DOC));
    let wrong: Vec<String> = expected
        .iter()
        .filter_map(|(key, spellings)| {
            let cell = listed.get(key).map_or("(no row)", String::as_str);
            let words: Vec<&str> = cell.split([',', ' ']).collect();
            let stated = spellings.iter().any(|spelling| {
                cell.contains(spelling.as_str()) || words.contains(&spelling.as_str())
            });
            (!stated).then(|| {
                format!("{key}: the document says {cell}, the schema applies {spellings:?}")
            })
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{SETUP_DOC} states defaults the schema does not apply:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn the_setup_document_lists_every_policy_key_and_no_other() {
    // No one policy can set every key: an endpoint and a Foundry resource
    // exclude each other. The two fixtures together set them all.
    let mut schema = BTreeSet::new();
    for fixture in [EVERY_KEY, EVERY_FOUNDRY_KEY] {
        let policy = anvil_types::policy::parse(fixture, Path::new("every-key.toml"))
            .expect("the fixture is a valid policy");
        let value = toml::Value::try_from(&policy).expect("a policy serializes");
        schema_keys(&value, "", &mut schema);
    }
    let listed = guide_keys(&read_doc(SETUP_DOC));
    let undocumented: Vec<&String> = schema.difference(&listed).collect();
    let unknown: Vec<&String> = listed.difference(&schema).collect();
    assert!(
        undocumented.is_empty() && unknown.is_empty(),
        "{SETUP_DOC} and the policy schema disagree.\n\
         keys in the schema the document does not list: {undocumented:?}\n\
         keys the document lists that the schema does not have: {unknown:?}"
    );
}
