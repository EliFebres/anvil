//! Code paths that were taken out of Anvil stay out.
//!
//! Anvil is one policy file, one model, one loop and Windows only. This
//! test walks every source file under `crates/` (code and tests alike)
//! and fails when it finds a name that belongs to something that is gone:
//! another way to configure, to extend or to approve in advance, another
//! provider, another operating system. Comments are blanked first, so
//! prose never counts; string literals are kept, so a removed name inside
//! a string still counts. The files beside `crates/` that steer a build
//! (the manifests, the lint and dependency rules, the task file and the
//! workflows) are read too.
//!
//! Some names are spelled on purpose in tests, which prove that a flag or
//! a variable of that name does nothing. Those names ([`REMOVED_FROM_CODE`])
//! are looked for in the code that ships only: not in test files and not
//! in a file's test module.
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
            "Decision|run_",
            "hooks?|hooks?_",
            "runner|pre_tool",
            "_use|post_tool",
            r"_use)\b|\bmod\s+ho",
            r"oks?\b",
        ],
    },
    Removed {
        what: "the review and verify phases of the loop",
        pieces: &[
            r"\b(run_",
            r"review\w*|run_",
            "verify|Review",
            "Verdict|State::",
            "Review|State::",
            "Verify|Phase::",
            "Review|Phase::",
            r"Verify)\b",
        ],
    },
    Removed {
        what: "flags that approve in advance",
        pieces: &["--", r"yes\b|allow", "[-_]tool"],
    },
    Removed {
        what: "code for an operating system other than Windows",
        pieces: &[
            r"\bun",
            r"ix\b|target",
            "_os|target",
            "_family|env::con",
            r"sts\b",
        ],
    },
    Removed {
        what: "loading keys from a file of environment variables",
        pieces: &["(?i)dot", "env"],
    },
    Removed {
        what: "the project trust file",
        pieces: &[
            "trust",
            r"(ed)?\.toml|Trust",
            "Store|Trust",
            "Decision|Trust",
            "Record",
        ],
    },
    Removed {
        what: "a variable that moves Anvil's home folder",
        pieces: &["ANVIL", "_HOME"],
    },
    Removed {
        what: "a second provider protocol",
        pieces: &["(?i)anth", "ropic|x-api", "-key"],
    },
    Removed {
        what: "a crate beside anvil-types, anvil-core and anvil-cli",
        pieces: &["anvil[-_](aud", "it|t", r"ui|compat|memory)\b"],
    },
    Removed {
        what: "handing work to another agent",
        pieces: &["(?i)deleg", "at|sub[-_]?ag", "ent|spawn_ag", "ent"],
    },
];

/// Names that must not come back into the code that ships. Tests spell
/// some of them to prove they do nothing, so test code is not searched.
const REMOVED_FROM_CODE: &[Removed] = &[
    Removed {
        what: "a flag, field or setting that approves in advance",
        pieces: &[
            "(?i)auto[-_]?appr",
            "ov|assume[-_]?y",
            r"es|\bye",
            r"s\s*:\s*bool|skip[-_]?(pl",
            "an|appr",
            "oval|perm",
            "ission)|--appr",
            "ove",
        ],
    },
    Removed {
        what: "a variable of Anvil's own, other than the build commit and the example key name",
        pieces: &[r"\bANVIL", "_[A-Z0-9_]+|\"ANVIL", "_?\""],
    },
];

/// The two names with Anvil's prefix that the shipped code may hold: the
/// build commit, read when Anvil is compiled, and the variable the example
/// policy names for the API key.
const OWN_NAMES: [&[&str]; 2] = [&["ANVIL", "_BUILD_SHA"], &["ANVIL", "_API_KEY"]];

/// A build that is not for Windows must fail to compile, and each crate
/// says so with one guarded `compile_error!`. That guard is the only
/// place the negated Windows condition may appear: not in `cfg!`, not in
/// `cfg_attr`, not inside `all(..)` or `any(..)`.
fn windows_only_guard_misuse(code: &str) -> Vec<usize> {
    let negated = regex::Regex::new(&[r"not\s*\(\s*", r"windows\s*\)"].concat())
        .expect("the pattern compiles");
    negated
        .find_iter(code)
        .filter(|found| {
            let before = code[..found.start()].trim_end();
            let guarded = before
                .strip_suffix('(')
                .is_some_and(|rest| rest.trim_end().ends_with("#[cfg"));
            let after = code[found.end()..].trim_start();
            let closed = after
                .strip_prefix(')')
                .and_then(|rest| rest.trim_start().strip_prefix(']'))
                .is_some_and(|rest| rest.trim_start().starts_with("compile_error!"));
            !(guarded && closed)
        })
        .map(|found| found.start())
        .collect()
}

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

/// Whether a path under `crates/` holds test code only.
fn is_test_file(relative: &str) -> bool {
    relative.contains("/tests/")
        || relative.ends_with("/tests.rs")
        || relative.ends_with("_tests.rs")
        || relative.ends_with("/test_support.rs")
}

/// The files outside `crates/` that steer a build or a release.
fn build_files(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = [
        "Cargo.toml",
        "clippy.toml",
        "deny.toml",
        "justfile",
        "policy.example.toml",
        "rust-toolchain.toml",
    ]
    .iter()
    .map(|name| root.join(name))
    .collect();
    let workflows = root.join(".github").join("workflows");
    let entries = std::fs::read_dir(&workflows)
        .unwrap_or_else(|err| panic!("{}: {err}", workflows.display()));
    files.extend(entries.map(|entry| entry.expect("directory entry").path()));
    files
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

/// Every finding of [`REMOVED_FROM_CODE`] in the shipped code of one Rust
/// file, as `line: what (matched text)`.
fn code_findings(text: &str) -> Vec<String> {
    let code = strip(non_test_code(text), true);
    let own: Vec<String> = OWN_NAMES.iter().map(|pieces| pieces.concat()).collect();
    let mut found = Vec::new();
    for removed in REMOVED_FROM_CODE {
        let pattern = regex::Regex::new(&removed.pieces.concat()).expect("the pattern compiles");
        for hit in pattern.find_iter(&code) {
            if own.iter().any(|name| name == hit.as_str()) {
                continue;
            }
            found.push(format!(
                "{}: {} (`{}`)",
                line_of(&code, hit.start()),
                removed.what,
                hit.as_str()
            ));
        }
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
    others.extend(build_files(&repo_root()));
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
                .to_string_lossy()
                .replace('\\', "/");
            let mut found = findings(&text, is_rust);
            if is_rust && !is_test_file(&shown) {
                found.extend(code_findings(&text));
            }
            problems.extend(
                found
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
        join(&["#[cfg(un", "ix)]\nfn f() {}"]),
        join(&["#[cfg(not(", "windows))]\nfn f() {}"]),
        join(&["if cfg!(target", "_os = \"linux\") {}"]),
        join(&["dot", "envy::from_path(path)"]),
        join(&["home.join(\"trust", ".toml\")"]),
        join(&["std::env::var(\"ANVIL", "_HOME\")"]),
        join(&["Protocol::Anth", "ropic => {}"]),
        join(&["registry.register(Deleg", "ateTool::new());"]),
        join(&["if cfg!(un", "ix) {}"]),
        join(&["#[cfg(all(un", "ix, feature = \"x\"))]\nfn f() {}"]),
        join(&["#[cfg(any(un", "ix))]\nfn f() {}"]),
        join(&["#[cfg_attr(not(", "windows), allow(dead_code))]\nfn f() {}"]),
        join(&["#[cfg(all(not(", "windows), test))]\nfn f() {}"]),
        join(&["if cfg!(not(", "windows)) {}"]),
        join(&["let os = std::env::con", "sts::OS;"]),
        join(&["mod ho", "oks;"]),
        join(&["fn run_", "hooks(event: &str) {}"]),
        join(&["let runner = hook", "_runner();"]),
        join(&["self.run_", "reviewer().await"]),
        join(&["match phase { Phase::", "Review => {} }"]),
        join(&["home.join(\"trust", "ed.toml\")"]),
        join(&["let record: Trust", "Record = load();"]),
        join(&["request.header(\"x-api", "-key\", key)"]),
        join(&["tools.register(Sub", "agentTool);"]),
        join(&["fn spawn_ag", "ent(task: &str) {}"]),
        join(&["use anvil_aud", "it::chain::verify;"]),
        join(&["anvil-t", "ui.workspace = true"]),
        join(&["anvil-mem", "ory = { path = \"crates/x\" }"]),
    ];
    for text in &back {
        assert!(!findings(text, true).is_empty(), "not found: {text}");
    }
    let back_in_code = [
        join(&["#[arg(long)]\nye", "s: bool,"]),
        join(&["pub auto_appr", "ove: bool,"]),
        join(&["if policy.AutoAppr", "ove {}"]),
        join(&["args.push(\"--appr", "ove\");"]),
        join(&["let skip_pl", "an = true;"]),
        join(&["std::env::var(\"ANVIL", "_DIR\")"]),
        join(&["read(\"ANVIL", "_POLICY\")"]),
        join(&["read(\"ANVIL", "_CONFIG\")"]),
        join(&["read(\"ANVIL", "_NO_ANIMATION\")"]),
        join(&["read(concat!(\"ANVIL", "\", \"_HOME\"))"]),
        join(&["read(concat!(\"ANVIL", "_\", \"DIR\"))"]),
    ];
    for text in &back_in_code {
        assert!(!code_findings(text).is_empty(), "not found: {text}");
    }
    let fine_in_code = [
        join(&["option_env!(\"ANVIL", "_BUILD_SHA\")"]),
        join(&["api_key_env = \\\"ANVIL", "_API_KEY\\\""]),
        "let eyes: bool = true;".to_owned(),
        "const LOGO: &str = \"ANVIL LOGO\";".to_owned(),
        join(&[
            "fn f() {}\n#[cfg(test)]\nmod tests {\n    const V: &str = \"ANVIL",
            "_POLICY\";\n}\n",
        ]),
    ];
    for text in &fine_in_code {
        assert_eq!(code_findings(text), Vec::<String>::new(), "{text}");
    }
    assert!(is_test_file("crates/anvil-cli/tests/cli.rs"));
    assert!(is_test_file("crates/anvil-cli/src/session_tests.rs"));
    assert!(is_test_file("crates/anvil-cli/src/check/tests.rs"));
    assert!(!is_test_file("crates/anvil-cli/src/main.rs"));
    let fine = [
        "match self.gate.review(&plan) { PlanDecision::Approve => {} }".to_owned(),
        "let verified = verify(&text)?;".to_owned(),
        "pub fn verify(text: &str) -> Result<Vec<SealedRecord>, LogError> {".to_owned(),
        "let previous = std::panic::take_hook();".to_owned(),
        "std::panic::set_hook(Box::new(f));".to_owned(),
        "LogEvent::SessionStart { anvil_version, model, .. }".to_owned(),
        "use anvil_core::log::SessionLog;".to_owned(),
        "insta::assert_snapshot!(\"anvil__tui__app\", text);".to_owned(),
        "#[cfg(windows)]".to_owned(),
        "let trusted = is_trusted(sid);".to_owned(),
        "let home = std::env::var(\"USERPROFILE\");".to_owned(),
        "let hooks = dir.join(\".git\").join(\"hooks\");".to_owned(),
        "fn plant_hook(dir: &Path, name: &str) {}".to_owned(),
        "let community = \"a unixlike name\";".to_owned(),
        "let exe = std::env::current_exe();".to_owned(),
        "let subcommand = args.first();".to_owned(),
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
