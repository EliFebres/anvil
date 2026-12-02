//! Code paths that were taken out of Anvil stay out.
//!
//! Anvil is one policy file, one model, one loop and Windows only. This
//! test walks every source file under `crates/` (code and tests alike)
//! and fails when it finds a name that belongs to something that is gone:
//! another way to configure, to extend or to approve in advance, another
//! provider, another operating system. Comments are blanked first, so
//! prose never counts; string literals are kept, so a removed name inside
//! a string still counts.
//!
//! Every pattern below is written in pieces and joined when the test
//! runs. This file therefore holds none of the names it looks for and
//! passes its own scan without being left out of it.

mod common;

use std::path::{Path, PathBuf};

use common::{rust_files, strip};

/// One thing that must not come back: what it was, and the pattern that
/// finds it.
struct Removed {
    /// What the pattern stands for, for the failure message.
    what: &'static str,
    /// The regular expression, in pieces that are joined before use.
    pieces: &'static [&'static str],
}

/// The patterns. Each is narrow enough to leave ordinary words alone: the
/// plan gate's `review` method, the hash chain's `verify`, the panic hook
/// of the terminal UI and `SessionStart` log records all pass.
const REMOVED: &[Removed] = &[
    Removed {
        what: "the model context protocol client",
        pieces: &["(?i)m", "cp"],
    },
    Removed {
        what: "hooks that run programs around tool calls",
        pieces: &[
            r"\b(Hook",
            "Runner|Pre",
            "ToolUse|Post",
            "ToolUse|Tool",
            "Hook|Hook",
            r"Decision)\b",
        ],
    },
    Removed {
        what: "the review and verify phases of the loop",
        pieces: &[
            r"\b(run_",
            "review|run_",
            "verify|Review",
            "Verdict|State::",
            "Review|State::",
            r"Verify)\b",
        ],
    },
    Removed {
        what: "flags that approve in advance",
        pieces: &["--", r"yes\b|allow", "[-_]tool"],
    },
    Removed {
        what: "code for an operating system other than Windows",
        pieces: &[r"cfg\(\s*", r"unix\s*\)|target", "_os|target", "_family"],
    },
    Removed {
        what: "loading keys from a file of environment variables",
        pieces: &["(?i)dot", "env"],
    },
    Removed {
        what: "the project trust file",
        pieces: &["trust", r"\.toml|Trust", "Store|Trust", "Decision"],
    },
    Removed {
        what: "a variable that moves Anvil's home folder",
        pieces: &["ANVIL", "_HOME"],
    },
    Removed {
        what: "a second provider protocol",
        pieces: &["(?i)anth", "ropic"],
    },
    Removed {
        what: "handing work to another agent",
        pieces: &["(?i)deleg", "at"],
    },
];

/// A build that is not for Windows must fail to compile, and each crate
/// says so with one guarded `compile_error!`. That guard is the only
/// place the negated Windows condition may appear.
fn windows_only_guard_misuse(code: &str) -> Vec<usize> {
    let guard = regex::Regex::new(&["cfg", r"\(\s*not\(\s*", r"windows\s*\)\s*\)"].concat())
        .expect("the pattern compiles");
    guard
        .find_iter(code)
        .filter(|found| {
            let after = code[found.end()..].trim_start();
            let after = after.strip_prefix(']').unwrap_or(after).trim_start();
            !after.starts_with("compile_error!")
        })
        .map(|found| found.start())
        .collect()
}

/// The repository root, two levels above this crate.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every prompt, manifest and snapshot under `dir`: the files beside the
/// Rust sources that ship in, or describe, the binary.
fn other_text_files(dir: &Path, into: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|err| panic!("{}: {err}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            other_text_files(&path, into);
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "md" | "toml" | "snap" | "py"))
        {
            into.push(path);
        }
    }
}

/// The 1-based line of a byte offset.
fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

/// Every finding in one file's text, as `line: what (matched text)`.
fn findings(text: &str, is_rust: bool) -> Vec<String> {
    let code = if is_rust {
        strip(text, true)
    } else {
        text.to_owned()
    };
    let mut found = Vec::new();
    for removed in REMOVED {
        let pattern = regex::Regex::new(&removed.pieces.concat()).expect("the pattern compiles");
        for hit in pattern.find_iter(&code) {
            found.push(format!(
                "{}: {} (`{}`)",
                line_of(&code, hit.start()),
                removed.what,
                hit.as_str()
            ));
        }
    }
    for offset in windows_only_guard_misuse(&code) {
        found.push(format!(
            "{}: a condition for a system other than Windows outside the compile guard",
            line_of(&code, offset)
        ));
    }
    found
}

#[test]
fn nothing_that_was_removed_is_named_in_the_source_tree() {
    let crates = repo_root().join("crates");
    let mut rust = Vec::new();
    rust_files(&crates, &mut rust);
    let mut others = Vec::new();
    other_text_files(&crates, &mut others);
    assert!(
        rust.len() > 50 && !others.is_empty(),
        "the walk found {} Rust files and {} others; is `crates/` where it was?",
        rust.len(),
        others.len()
    );
    let mut problems = Vec::new();
    for (files, is_rust) in [(&rust, true), (&others, false)] {
        for file in files {
            let text = std::fs::read_to_string(file).expect("read source");
            let shown = file
                .strip_prefix(repo_root())
                .unwrap_or(file)
                .display()
                .to_string();
            problems.extend(
                findings(&text, is_rust)
                    .into_iter()
                    .map(|finding| format!("{shown}:{finding}")),
            );
        }
    }
    assert!(
        problems.is_empty(),
        "names of removed code paths are back in the source tree:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_scan_finds_each_removed_name_and_leaves_ordinary_words_alone() {
    // Built from pieces for the same reason as the patterns.
    let join = |pieces: &[&str]| pieces.concat();
    let back = [
        join(&["let servers = load_m", "cp(path);"]),
        join(&["registry.set(Hook", "Runner::new());"]),
        join(&["match event { \"Pre", "ToolUse\" => {} }"]),
        join(&["self.run_", "review().await"]),
        join(&["let verdict: Review", "Verdict = parse(text);"]),
        join(&["args.push(\"--", "yes\");"]),
        join(&["#[arg(long = \"allow", "-tool\")]"]),
        join(&["#[cfg(", "unix)]\nfn f() {}"]),
        join(&["#[cfg(not(", "windows))]\nfn f() {}"]),
        join(&["if cfg!(target", "_os = \"linux\") {}"]),
        join(&["dot", "envy::from_path(path)"]),
        join(&["home.join(\"trust", ".toml\")"]),
        join(&["std::env::var(\"ANVIL", "_HOME\")"]),
        join(&["Protocol::Anth", "ropic => {}"]),
        join(&["registry.register(Deleg", "ateTool::new());"]),
    ];
    for text in &back {
        assert!(!findings(text, true).is_empty(), "not found: {text}");
    }
    let fine = [
        "match self.gate.review(&plan) { PlanDecision::Approve => {} }".to_owned(),
        "let verified = verify(&text)?;".to_owned(),
        "pub fn verify_log(text: &str) -> Result<Verified, AuditError> {".to_owned(),
        "let previous = std::panic::take_hook();".to_owned(),
        "std::panic::set_hook(Box::new(f));".to_owned(),
        "AuditEvent::SessionStart { mode, providers, roles, flags }".to_owned(),
        "#[cfg(windows)]".to_owned(),
        "let trusted = is_trusted(sid);".to_owned(),
        "let home = std::env::var(\"USERPROFILE\");".to_owned(),
        join(&[
            "#[cfg(not(",
            "windows))]\ncompile_error!(\"Windows only.\");",
        ]),
        join(&[
            "// a comment may name target",
            "_os or anything else\nfn f() {}",
        ]),
    ];
    for text in &fine {
        assert_eq!(findings(text, true), Vec::<String>::new(), "{text}");
    }
}
