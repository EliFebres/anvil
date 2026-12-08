//! Anvil reads its own environment in one place.
//!
//! `anvil_types::process_env` reads a variable for Anvil's own use, and
//! `anvil_types::child_env` copies the fixed list a started program gets.
//! This test walks the non-test code of every crate and fails when the
//! environment is read anywhere else, so a new variable that changes what
//! Anvil does cannot arrive unnoticed. Comments and string literals are
//! blanked first.
//!
//! The scan sees Anvil's own source only. A dependency may read a variable
//! of its own; the one known to matter, tokio's worker count, is covered by
//! `a_tokio_worker_threads_variable_cannot_crash_check` in `anvil-cli`.

mod common;

use std::path::{Path, PathBuf};

use common::{rust_files, strip};

/// The files that may read the environment, with how many reads each holds.
const ALLOWED: [(&str, usize); 2] = [
    // `read` (one variable) and `all` (for the redactor).
    ("crates/anvil-types/src/process_env.rs", 2),
    // `vars`, the environment of a started program.
    ("crates/anvil-types/src/child_env.rs", 1),
];

/// Test doubles compiled only for tests (`anvil-core`'s `test-support`
/// feature, which `cargo clippy` without test targets proves is off in a
/// normal build).
const TEST_ONLY: [&str; 1] = ["crates/anvil-core/src/test_support.rs"];

/// The text before the first inline test module: `#[cfg(test)]` followed
/// by `mod name {`. A `#[cfg(test)] mod name;` declaration does not end
/// the code, so the rest of the file is still checked.
fn non_test_code(text: &str) -> &str {
    const MARK: &str = "#[cfg(test)]";
    let mut from = 0;
    while let Some(found) = text[from..].find(MARK) {
        let at = from + found;
        let after = text[at + MARK.len()..].trim_start();
        let line = after.lines().next().unwrap_or_default();
        if line.starts_with("mod ") && line.contains('{') {
            return &text[..at];
        }
        from = at + MARK.len();
    }
    text
}

/// The 1-based lines of `code` that read the environment: a call of
/// `env::var`, `var_os`, `vars` or `vars_os` under any path, or an import
/// of one of them, which would let a bare `var("X")` through.
fn reads(code: &str) -> Vec<usize> {
    let code = strip(code, false);
    let pattern = regex::Regex::new(
        r"\benv\s*::\s*(?:(?:var|var_os|vars|vars_os)\b|\{[^}]*\b(?:var|var_os|vars|vars_os)\b|\*)",
    )
    .expect("the pattern compiles");
    pattern
        .find_iter(&code)
        .map(|found| code[..found.start()].matches('\n').count() + 1)
        .collect()
}

/// Whether a path under `crates/` holds test code only.
fn is_test_file(relative: &str) -> bool {
    relative.contains("/tests/")
        || relative.ends_with("/tests.rs")
        || relative.ends_with("_tests.rs")
        || TEST_ONLY.contains(&relative)
}

/// The repository root, two levels above this crate.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn only_one_module_reads_anvils_own_environment() {
    let root = repo_root();
    let mut files = Vec::new();
    rust_files(&root.join("crates"), &mut files);
    assert!(files.len() > 50, "found only {} Rust files", files.len());
    let mut problems = Vec::new();
    let mut seen = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        if is_test_file(&relative) {
            continue;
        }
        let text = std::fs::read_to_string(&file).expect("read source");
        let lines = reads(non_test_code(&text));
        match ALLOWED.iter().find(|(path, _)| *path == relative) {
            Some((path, count)) => {
                seen.push(*path);
                if lines.len() != *count {
                    problems.push(format!(
                        "{relative}: {} reads at lines {lines:?}, expected {count}",
                        lines.len()
                    ));
                }
            }
            None => problems.extend(lines.iter().map(|line| format!("{relative}:{line}"))),
        }
    }
    assert_eq!(
        seen.len(),
        ALLOWED.len(),
        "an allowed file is gone: {seen:?}"
    );
    assert!(
        problems.is_empty(),
        "read the environment through anvil_types::process_env::read instead:\n{}",
        problems.join("\n")
    );
}

/// Every place the shipped code asks for a variable, with how many times.
/// A new reader has to be added here, and with it to `docs/SETUP.md`.
const CALLERS: [(&str, usize); 5] = [
    // `NO_COLOR`.
    ("crates/anvil-cli/src/frontend.rs", 1),
    // `USERNAME`, `COMPUTERNAME` and `USERDOMAIN`, through one helper.
    ("crates/anvil-cli/src/log.rs", 1),
    // Whether the key variable is set, and the key for the one request
    // `anvil setup` makes to the endpoint the administrator typed.
    ("crates/anvil-cli/src/setup/system.rs", 1),
    // The whole environment, for the redactor.
    ("crates/anvil-cli/src/wiring.rs", 1),
    // The variable the policy names for the API key.
    ("crates/anvil-core/src/provider/mod.rs", 1),
];

#[test]
fn the_callers_of_the_one_module_are_exactly_the_listed_ones() {
    let root = repo_root();
    let mut files = Vec::new();
    rust_files(&root.join("crates"), &mut files);
    let call = regex::Regex::new(r"\bprocess_env\s*::\s*(?:read|all)\b|\bprocess_env\s*::\s*[{*]")
        .expect("the pattern compiles");
    let mut found = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        if is_test_file(&relative) || ALLOWED.iter().any(|(path, _)| *path == relative) {
            continue;
        }
        let text = std::fs::read_to_string(&file).expect("read source");
        let count = call.find_iter(&strip(non_test_code(&text), false)).count();
        if count > 0 {
            found.push((relative, count));
        }
    }
    found.sort();
    let expected: Vec<(String, usize)> = CALLERS
        .iter()
        .map(|(path, count)| ((*path).to_owned(), *count))
        .collect();
    assert_eq!(found, expected);
}

#[test]
fn the_scan_finds_every_spelling_of_a_read_and_no_other_use_of_env() {
    for text in [
        "fn f() { let v = std::env::var(\"X\"); }",
        "fn f() { let v = std::env::var_os(\"X\"); }",
        "use std::env;\nfn f() { for (k, v) in env::vars() {} }",
        "fn f() { let all = ::std::env::vars_os(); }",
        "fn f() { let v = std::env :: var(\"X\"); }",
        "use std::env::var;\nfn f() { let v = var(\"X\"); }",
        "use std::env::{args, var_os};\nfn f() { let v = var_os(\"X\"); }",
        "use std::env::*;\nfn f() { let v = var(\"X\"); }",
    ] {
        assert_eq!(reads(text).len(), 1, "{text}");
    }
    for text in [
        "fn f() { let dir = std::env::current_dir(); }",
        "fn f() { let exe = std::env::current_exe(); let args = std::env::args(); }",
        "const V: &str = env!(\"CARGO_PKG_VERSION\");",
        "const C: Option<&str> = option_env!(\"ANVIL_BUILD_SHA\");",
        "// std::env::var(\"X\") in a comment\nfn f() {}",
        "fn f() { let text = \"std::env::var(X)\"; }",
        "fn f() { let v = anvil_types::process_env::read(\"X\"); }",
        "fn f() { let variable = env_or_unknown(\"X\"); }",
    ] {
        assert_eq!(reads(text), Vec::<usize>::new(), "{text}");
    }
    let hidden = "#[cfg(test)]\nmod helpers;\nfn f() { std::env::var(\"X\"); }\n#[cfg(test)]\nmod tests {\n    fn g() { std::env::var(\"Y\"); }\n}\n";
    assert_eq!(reads(non_test_code(hidden)), [3]);
}
