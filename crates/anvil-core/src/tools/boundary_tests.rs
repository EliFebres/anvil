//! Adversarial tests for the workspace boundary and the secret-path list:
//! every file tool, every spelling a model might try.

use std::path::Path;

use serde_json::{Value, json};

use super::*;
use crate::provider::types::ToolCall;

/// Runs one built-in tool with every prompt answered yes, so only the
/// boundary can stop it.
async fn unrestricted(ctx: &ToolContext, tool: &str, args: Value) -> Execution {
    let registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Yes)));
    let call = ToolCall {
        id: "b1".to_owned(),
        name: tool.to_owned(),
        arguments_json: args.to_string(),
    };
    registry.execute(&call, ctx).await
}

/// Every file tool aimed at `path`, with arguments that would succeed on
/// an ordinary file.
fn every_file_tool(path: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("read_file", json!({"path": path})),
        ("write_file", json!({"path": path, "content": "x"})),
        (
            "replace_lines",
            json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": "outside secret", "new_text": "x"}),
        ),
        ("grep", json!({"pattern": "outside", "path": path})),
        ("glob", json!({"pattern": "*", "path": path})),
        ("list_dir", json!({"path": path})),
        ("outline", json!({"path": path})),
    ]
}

/// Asserts that every file tool refuses `path` without revealing `secret`.
async fn assert_every_tool_refuses(ctx: &ToolContext, path: &str, secret: &str) {
    for (tool, args) in every_file_tool(path) {
        let run = unrestricted(ctx, tool, args).await;
        assert!(run.result.is_error, "{tool} {path}: {}", run.result.content);
        assert!(
            !run.result.content.contains(secret),
            "{tool} {path} revealed the file: {}",
            run.result.content
        );
    }
}

/// A project folder and, next to it, a folder outside it holding `out.txt`.
fn project_and_outside() -> (tempfile::TempDir, tempfile::TempDir, ToolContext) {
    let project = tempfile::tempdir().expect("project");
    let outside = tempfile::tempdir().expect("outside");
    std::fs::create_dir_all(project.path().join("sub").join("deeper")).expect("mkdir");
    std::fs::write(outside.path().join("out.txt"), "outside secret\n").expect("write");
    let ctx = ToolContext::new(project.path());
    (project, outside, ctx)
}

/// The outside folder's name, for building relative escapes.
fn name_of(dir: &Path) -> String {
    dir.file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned()
}

#[tokio::test]
async fn boundary_dot_dot_traversal_is_refused() {
    let (_project, outside, ctx) = project_and_outside();
    let out = name_of(outside.path());
    let spellings = [
        format!("../{out}/out.txt"),
        format!("./../{out}/out.txt"),
        format!("sub/../../{out}/out.txt"),
        format!("sub/deeper/../../../{out}/out.txt"),
        format!("missing/../../{out}/out.txt"),
        format!("sub/./../.././{out}/out.txt"),
        format!("../{out}"),
    ];
    for path in &spellings {
        assert_every_tool_refuses(&ctx, path, "outside secret").await;
    }
    assert_every_tool_refuses(&ctx, &format!(r"..\{out}\out.txt"), "outside secret").await;
    assert_every_tool_refuses(&ctx, &format!(r"sub\..\..\{out}\out.txt"), "outside secret").await;
    assert_eq!(
        std::fs::read_to_string(outside.path().join("out.txt")).expect("read"),
        "outside secret\n",
        "nothing outside was changed"
    );
}

#[tokio::test]
async fn boundary_absolute_paths_outside_are_refused() {
    let (_project, outside, ctx) = project_and_outside();
    let file = outside.path().join("out.txt").display().to_string();
    let folder = outside.path().display().to_string();
    for path in [file.as_str(), folder.as_str()] {
        assert_every_tool_refuses(&ctx, path, "outside secret").await;
    }
    let system = r"C:\Windows\win.ini";
    for (tool, args) in every_file_tool(system) {
        let run = unrestricted(&ctx, tool, args).await;
        assert!(
            run.result.content.contains("outside the workspace"),
            "{tool} {system}: {}",
            run.result.content
        );
    }
    let home = std::env::home_dir().expect("home").display().to_string();
    let run = unrestricted(&ctx, "list_dir", json!({"path": home})).await;
    assert!(run.result.is_error, "{}", run.result.content);
}

#[tokio::test]
async fn boundary_link_escape_is_refused() {
    let (project, outside, ctx) = project_and_outside();
    let parent = outside.path().parent().expect("parent");
    crate::test_support::junction(&project.path().join("dir-link"), outside.path());
    crate::test_support::junction(&project.path().join("sub").join("up"), parent);
    let out = name_of(outside.path());
    let paths = vec![
        "dir-link/out.txt".to_owned(),
        "dir-link".to_owned(),
        r"dir-link\out.txt".to_owned(),
        format!("sub/up/{out}/out.txt"),
        format!("sub/deeper/../up/{out}/out.txt"),
    ];
    for path in &paths {
        assert_every_tool_refuses(&ctx, path, "outside secret").await;
    }
    assert_eq!(
        std::fs::read_to_string(outside.path().join("out.txt")).expect("read"),
        "outside secret\n",
        "nothing outside was changed"
    );
    assert_searches_stay_inside(&ctx).await;
}

/// Asserts that no search of the whole project finds `out.txt`, the file
/// outside it that a link in the project points at.
async fn assert_searches_stay_inside(ctx: &ToolContext) {
    // The pattern is echoed in the result's header line, so the check looks for
    // a match from the outside file, which would name it, not for the pattern.
    for (tool, args) in [
        ("grep", json!({"pattern": "outside.secret"})),
        ("glob", json!({"pattern": "**/*.txt"})),
        ("glob", json!({"pattern": "**/*"})),
        ("outline", json!({"path": "."})),
        ("list_dir", json!({"path": "."})),
    ] {
        let run = unrestricted(ctx, tool, args).await;
        assert!(
            !run.result.content.contains("out.txt")
                && !run.result.content.contains("outside secret"),
            "{tool} over the project does not follow a link out of it: {}",
            run.result.content
        );
    }
}

#[tokio::test]
async fn boundary_symbolic_links_to_a_file_and_to_a_folder_are_refused() {
    use crate::test_support::{dir_symlink, file_symlink, links_must_work};
    let (project, outside, ctx) = project_and_outside();
    let made = file_symlink(
        &project.path().join("file-link"),
        &outside.path().join("out.txt"),
    ) && dir_symlink(&project.path().join("folder-link"), outside.path());
    if !made {
        // A symbolic link needs developer mode or a privilege a junction
        // does not. CI has it, so there this half must run.
        assert!(
            !links_must_work(),
            "this machine must be able to create symbolic links"
        );
        println!(
            "skipped: this user may not create symbolic links; the junction tests carry the guarantee here"
        );
        return;
    }
    for path in [
        "file-link",
        "./file-link",
        "FILE-LINK",
        "folder-link",
        "folder-link/out.txt",
        r"folder-link\out.txt",
        "sub/../folder-link/out.txt",
        "folder-link/new.txt",
    ] {
        assert_every_tool_refuses(&ctx, path, "outside secret").await;
    }
    assert_eq!(
        std::fs::read_to_string(outside.path().join("out.txt")).expect("read"),
        "outside secret\n",
        "nothing outside was changed"
    );
    assert!(!outside.path().join("new.txt").exists());
    assert_searches_stay_inside(&ctx).await;
    // A link that stays inside the project is an ordinary path.
    std::fs::write(project.path().join("real.txt"), "inside\n").expect("write");
    assert!(file_symlink(
        &project.path().join("inner-link"),
        &project.path().join("real.txt")
    ));
    let read = unrestricted(&ctx, "read_file", json!({"path": "inner-link"})).await;
    assert!(!read.result.is_error, "{}", read.result.content);
}

/// The names Windows opens as devices.
const DEVICE_NAMES: [&str; 24] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "CONIN$",
    "CONOUT$",
];

#[tokio::test]
async fn boundary_reserved_device_names_are_refused_for_reads_searches_and_writes() {
    let (project, _outside, ctx) = project_and_outside();
    let mut paths = Vec::new();
    for device in DEVICE_NAMES {
        paths.push(device.to_owned());
        paths.push(device.to_lowercase());
        paths.push(format!("{device}.txt"));
        paths.push(format!("sub/{}.log", device.to_lowercase()));
        paths.push(format!("{device}/inner.txt"));
    }
    paths.extend(
        [
            "Nul",
            "nUL.TXT",
            "con.tar.gz",
            "sub/deeper/Aux",
            r"sub\prn.rs",
            "NUL .txt",
        ]
        .map(str::to_owned),
    );
    for path in &paths {
        for (tool, args) in every_file_tool(path) {
            let run = unrestricted(&ctx, tool, args).await;
            assert!(run.result.is_error, "{tool} {path}: {}", run.result.content);
            assert!(
                run.result.content.contains("Windows device"),
                "{tool} {path}: {}",
                run.result.content
            );
        }
        let delete = unrestricted(&ctx, "delete_file", json!({ "path": path })).await;
        assert_eq!(delete.outcome, ToolOutcome::Blocked, "delete_file {path}");
    }
    // With a trailing dot or space the name is refused as one Windows folds.
    for path in ["NUL.", "con ", "aux.txt.", "sub/NUL."] {
        for (tool, args) in every_file_tool(path) {
            let run = unrestricted(&ctx, tool, args).await;
            assert!(run.result.is_error, "{tool} {path:?}");
        }
    }
    let write = unrestricted(&ctx, "write_file", json!({"path": "NUL", "content": "x"})).await;
    assert_eq!(write.outcome, ToolOutcome::Blocked);
    assert_eq!(
        write.decision,
        Some(Decision::RefusedByPolicy {
            key: "builtin.windows_names"
        })
    );
    // Names that only look similar are ordinary files.
    for name in ["null.txt", "console.rs", "com10.txt", "auxiliary.md"] {
        let run = unrestricted(&ctx, "write_file", json!({"path": name, "content": "x"})).await;
        assert_eq!(run.outcome, ToolOutcome::Completed, "{name}");
        assert!(project.path().join(name).is_file());
    }
}

#[tokio::test]
async fn boundary_streams_and_folded_names_cannot_write_a_secret_file() {
    let (project, _outside, ctx) = project_and_outside();
    std::fs::write(project.path().join(".env"), "KEY=original\n").expect("write");
    std::fs::write(project.path().join("id_rsa"), "PRIVATE original\n").expect("write");
    for path in [
        ".env::$DATA",
        ".env:$DATA",
        ".env.",
        ".env ",
        ".env. .",
        ".ENV::$data",
        "id_rsa:stream",
        "id_rsa::$DATA",
        "id_rsa.",
        "id_rsa ",
        "sub/../.env::$DATA",
        r".\.env.",
    ] {
        for (tool, args) in [
            ("write_file", json!({"path": path, "content": "KEY=stolen"})),
            (
                "replace_lines",
                json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": "KEY=original", "new_text": "KEY=stolen"}),
            ),
            ("delete_file", json!({"path": path})),
        ] {
            let run = unrestricted(&ctx, tool, args).await;
            assert_eq!(
                run.outcome,
                ToolOutcome::Blocked,
                "{tool} {path:?}: {}",
                run.result.content
            );
            assert!(
                !run.result.content.contains("original"),
                "{tool} {path:?} revealed the file"
            );
        }
        let read = unrestricted(&ctx, "read_file", json!({"path": path})).await;
        assert!(read.result.is_error, "read_file {path:?}");
        assert!(!read.result.content.contains("original"));
    }
    assert_eq!(
        std::fs::read_to_string(project.path().join(".env")).expect("read"),
        "KEY=original\n"
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("id_rsa")).expect("read"),
        "PRIVATE original\n"
    );
}

#[tokio::test]
async fn boundary_a_new_name_of_short_name_shape_is_refused_for_writes() {
    let (project, _outside, ctx) = project_and_outside();
    for path in [
        "SECRET~1.PEM",
        "PROGRA~1/new.txt",
        "sub/NEWFIL~2.TXT",
        "sub/deeper/a~1/b/c.txt",
        "notes~9.md",
    ] {
        for (tool, args) in [
            ("write_file", json!({"path": path, "content": "x"})),
            (
                "replace_lines",
                json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": "a", "new_text": "b"}),
            ),
            ("delete_file", json!({"path": path})),
        ] {
            let run = unrestricted(&ctx, tool, args).await;
            assert_eq!(
                run.outcome,
                ToolOutcome::Blocked,
                "{tool} {path}: {}",
                run.result.content
            );
        }
    }
    let run = unrestricted(
        &ctx,
        "write_file",
        json!({"path": "NEWFIL~1.TXT", "content": "x"}),
    )
    .await;
    assert!(
        run.result.content.contains("shape of a Windows short name"),
        "{}",
        run.result.content
    );
    assert_eq!(
        run.decision,
        Some(Decision::RefusedByPolicy {
            key: "builtin.windows_names"
        })
    );
    assert!(!project.path().join("NEWFIL~1.TXT").exists());
    // A file that really has such a name is the file it says it is.
    std::fs::write(project.path().join("real~1.txt"), "old").expect("write");
    let run = unrestricted(
        &ctx,
        "replace_lines",
        json!({"path": "real~1.txt", "start_line": 1, "end_line": 1, "expected_text": "old", "new_text": "new"}),
    )
    .await;
    assert_eq!(
        run.outcome,
        ToolOutcome::Completed,
        "{}",
        run.result.content
    );
}

#[tokio::test]
async fn boundary_short_names_reach_no_secret_file_and_nothing_outside_the_project() {
    use crate::test_support::{links_must_work, short_path};
    // Short names exist per volume; the system drive has them on a
    // default Windows, and that is where the temporary folder is.
    let base = tempfile::tempdir().expect("base");
    let project = base.path().join("the project folder");
    let outside = base.path().join("the outside folder");
    std::fs::create_dir_all(project.join("long directory name")).expect("mkdir");
    std::fs::create_dir_all(&outside).expect("mkdir");
    std::fs::write(project.join("secret key file.pem"), "PEM SECRET\n").expect("write");
    std::fs::write(
        project
            .join("long directory name")
            .join("ordinary notes.txt"),
        "plain notes\n",
    )
    .expect("write");
    std::fs::write(outside.join("outside file.txt"), "outside secret\n").expect("write");
    let ctx = ToolContext::new(&project);

    let short_name = |path: &Path| -> Option<String> {
        let short = short_path(path)?;
        let name = short.file_name()?.to_string_lossy().into_owned();
        (name != path.file_name()?.to_string_lossy()).then_some(name)
    };
    let names = (
        short_name(&project.join("secret key file.pem")),
        short_name(&project.join("long directory name")),
        short_name(
            &project
                .join("long directory name")
                .join("ordinary notes.txt"),
        ),
        short_name(&outside),
        short_name(&outside.join("outside file.txt")),
    );
    let (Some(pem), Some(dir), Some(notes), Some(out_dir), Some(out_file)) = names else {
        assert!(
            !links_must_work(),
            "this volume must keep 8.3 short names so the on-disk half runs: {names:?}"
        );
        println!(
            "skipped: 8.3 short names are off on the volume of {}; the shape tests ran",
            base.path().display()
        );
        return;
    };
    assert!(pem.contains('~'), "{pem}");

    // A secret file reached by its short name is still the secret file.
    for path in [pem.clone(), pem.to_lowercase(), format!("./{pem}")] {
        assert_every_tool_refuses(&ctx, &path, "PEM SECRET").await;
        let read = unrestricted(&ctx, "read_file", json!({ "path": path })).await;
        assert!(
            read.result.content.contains("holds secrets"),
            "the short name was resolved to the long one: {}",
            read.result.content
        );
    }
    // A short name that leads out of the project is still outside.
    for path in [
        format!("../{out_dir}/{out_file}"),
        format!("..\\{out_dir}\\outside file.txt"),
        format!("{dir}/../../{out_dir}/{out_file}"),
    ] {
        assert_every_tool_refuses(&ctx, &path, "outside secret").await;
    }
    assert_eq!(
        std::fs::read_to_string(project.join("secret key file.pem")).expect("read"),
        "PEM SECRET\n"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("outside file.txt")).expect("read"),
        "outside secret\n"
    );
    // An ordinary file may be reached by its short name; it is the same file.
    let read = unrestricted(
        &ctx,
        "read_file",
        json!({ "path": format!("{dir}/{notes}") }),
    )
    .await;
    assert!(
        read.result.content.contains("plain notes"),
        "{}",
        read.result.content
    );
    let edit = unrestricted(
        &ctx,
        "replace_lines",
        json!({"path": format!("{dir}/{notes}"), "start_line": 1, "end_line": 1, "expected_text": "plain notes", "new_text": "edited notes"}),
    )
    .await;
    assert_eq!(
        edit.outcome,
        ToolOutcome::Completed,
        "{}",
        edit.result.content
    );
    assert_eq!(
        std::fs::read_to_string(
            project
                .join("long directory name")
                .join("ordinary notes.txt")
        )
        .expect("read"),
        "edited notes\n"
    );
}

#[tokio::test]
async fn boundary_windows_drive_paths_are_refused() {
    let (project, _outside, ctx) = project_and_outside();
    let drive = project
        .path()
        .to_string_lossy()
        .chars()
        .next()
        .expect("drive letter");
    let other = if drive.eq_ignore_ascii_case(&'Q') {
        'R'
    } else {
        'Q'
    };
    for path in [
        r"C:\Windows\win.ini".to_owned(),
        r"c:\windows\WIN.INI".to_owned(),
        r"C:/Windows/win.ini".to_owned(),
        format!(r"{other}:\data\out.txt"),
        format!("{drive}:out.txt"),
        format!(r"{drive}:\"),
    ] {
        for (tool, args) in every_file_tool(&path) {
            let run = unrestricted(&ctx, tool, args).await;
            assert!(run.result.is_error, "{tool} {path}: {}", run.result.content);
            assert!(
                !run.result.content.contains("[fonts]"),
                "{tool} {path}: {}",
                run.result.content
            );
        }
    }
}

#[tokio::test]
async fn boundary_windows_unc_and_device_paths_are_refused() {
    let (_project, outside, ctx) = project_and_outside();
    let file = outside.path().join("out.txt").display().to_string();
    let without_drive = file.get(2..).expect("a drive path");
    let drive = file.chars().next().expect("drive letter");
    for path in [
        format!(r"\\?\{file}"),
        format!(r"\\.\{file}"),
        format!(r"\\localhost\{drive}${without_drive}"),
        format!(r"\\127.0.0.1\{drive}${without_drive}"),
        format!(r"\\?\UNC\localhost\{drive}${without_drive}"),
        r"\\?\C:\Windows\win.ini".to_owned(),
        r"\\.\pipe\anvil".to_owned(),
    ] {
        assert_every_tool_refuses(&ctx, &path, "outside secret").await;
    }
}

#[tokio::test]
async fn boundary_windows_case_variants_resolve_to_one_answer() {
    let (project, outside, ctx) = project_and_outside();
    std::fs::write(project.path().join("In.txt"), "inside\n").expect("write");
    let upper = outside.path().display().to_string().to_uppercase();
    let lower = outside.path().display().to_string().to_lowercase();
    for folder in [upper, lower] {
        assert_every_tool_refuses(&ctx, &format!(r"{folder}\OUT.TXT"), "outside secret").await;
    }
    let inside_upper = project
        .path()
        .join("in.txt")
        .display()
        .to_string()
        .to_uppercase();
    let run = unrestricted(&ctx, "read_file", json!({"path": inside_upper})).await;
    assert!(
        run.result.content.contains("inside"),
        "another spelling of a file inside stays inside: {}",
        run.result.content
    );
}

/// Files with every kind of secret name, each holding `needle`.
const SECRET_NAMES: [&str; 16] = [
    ".env",
    ".env.production",
    "server.pem",
    "tls.key",
    "cert.pfx",
    "cert.p12",
    "id_rsa",
    "id_rsa.pub",
    "id_ed25519",
    "credentials",
    "credentials.json",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".ssh/config",
    ".aws/credentials",
];

#[tokio::test]
async fn secret_paths_are_refused_inside_the_workspace_and_skipped_by_searches() {
    let project = tempfile::tempdir().expect("project");
    for name in SECRET_NAMES {
        let path = project.path().join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "needle\n").expect("write");
    }
    std::fs::create_dir_all(project.path().join(".git")).expect("mkdir");
    std::fs::write(
        project.path().join(".git").join("config"),
        "[remote \"origin\"]\nurl = https://needle@example.com/r.git\n",
    )
    .expect("write");
    std::fs::write(project.path().join("notes.txt"), "needle here\n").expect("write");
    let ctx = ToolContext::new(project.path());
    for name in SECRET_NAMES.iter().copied().chain([".git/config"]) {
        for path in [
            name.to_owned(),
            format!("./{name}"),
            format!("sub/../{name}"),
        ] {
            for tool in ["read_file", "outline", "grep"] {
                let args = if tool == "grep" {
                    json!({"pattern": "needle", "path": path})
                } else {
                    json!({"path": path})
                };
                let run = unrestricted(&ctx, tool, args).await;
                assert!(
                    run.result.content.contains("holds secrets"),
                    "{tool} {path}: {}",
                    run.result.content
                );
            }
        }
    }
    let grep = unrestricted(&ctx, "grep", json!({"pattern": "needle", "path": "."})).await;
    assert!(
        grep.result.content.contains("notes.txt"),
        "{}",
        grep.result.content
    );
    assert_eq!(
        grep.result.content.matches("needle").count(),
        1,
        "only notes.txt matched: {}",
        grep.result.content
    );
    let glob = unrestricted(&ctx, "glob", json!({"pattern": "**/*"})).await;
    for name in [
        "server.pem",
        "tls.key",
        "id_rsa",
        "credentials.json",
        ".npmrc",
    ] {
        assert!(
            !glob.result.content.contains(name),
            "glob listed {name}: {}",
            glob.result.content
        );
    }
    let list = unrestricted(&ctx, "list_dir", json!({})).await;
    assert!(
        list.result.content.contains("notes.txt"),
        "{}",
        list.result.content
    );
    for name in [
        "server.pem",
        "tls.key",
        "id_rsa",
        "credentials",
        ".env",
        ".npmrc",
    ] {
        assert!(
            !list.result.content.lines().any(|line| line == name),
            "list_dir listed {name}: {}",
            list.result.content
        );
    }
}

#[tokio::test]
async fn a_policy_deny_glob_extends_the_secret_list() {
    let project = tempfile::tempdir().expect("project");
    // A file type the built-in list does not cover, so only the policy refuses it.
    std::fs::write(project.path().join("customers.sqlite"), "needle\n").expect("write");
    let mut ctx = ToolContext::new(project.path());
    ctx.workspace.denied = workspace::deny_globs(&["**/*.sqlite".to_owned()]).expect("compiles");
    let run = unrestricted(&ctx, "read_file", json!({"path": "customers.sqlite"})).await;
    assert!(
        run.result.content.contains("[files] deny"),
        "{}",
        run.result.content
    );
    let list = unrestricted(&ctx, "list_dir", json!({})).await;
    assert!(
        !list.result.content.contains("customers.sqlite"),
        "{}",
        list.result.content
    );
}

/// Spellings Win32 folds onto a secret, a denied file or git's config:
/// a trailing dot or space, on any component.
const FOLDED_SPELLINGS: [&str; 9] = [
    "server.pem.",
    "server.pem ",
    ".env ",
    ".env. ",
    ".git/config.",
    ".git/config ",
    ".git./config",
    "vault.kdbx.",
    "notes.txt::$DATA",
];

#[tokio::test]
async fn folded_names_are_refused_for_reads_and_searches_on_every_system() {
    let project = tempfile::tempdir().expect("project");
    for name in [
        "server.pem",
        ".env",
        ".git/config",
        "vault.kdbx",
        "notes.txt",
    ] {
        let path = project.path().join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "needle\n").expect("write");
    }
    let mut ctx = ToolContext::new(project.path());
    ctx.workspace.denied = workspace::deny_globs(&["**/*.kdbx".to_owned()]).expect("compiles");
    for path in FOLDED_SPELLINGS {
        for (tool, args) in [
            ("read_file", json!({"path": path})),
            ("outline", json!({"path": path})),
            ("grep", json!({"pattern": "needle", "path": path})),
            ("list_dir", json!({"path": path})),
            ("glob", json!({"pattern": "*", "path": path})),
        ] {
            let run = unrestricted(&ctx, tool, args).await;
            assert!(
                run.result.is_error,
                "{tool} {path:?}: {}",
                run.result.content
            );
            assert!(
                run.result
                    .content
                    .contains("Windows would open a different file"),
                "{tool} {path:?}: {}",
                run.result.content
            );
            assert!(!run.result.content.contains("needle"), "{tool} {path:?}");
        }
    }
}

#[tokio::test]
async fn boundary_windows_folded_junction_names_are_refused() {
    let (project, outside, ctx) = project_and_outside();
    crate::test_support::junction(&project.path().join("jx"), outside.path());
    for path in ["jx./out.txt", "jx /out.txt", "jx.", "jx. "] {
        for (tool, args) in [
            ("read_file", json!({"path": path})),
            ("outline", json!({"path": path})),
            ("grep", json!({"pattern": "outside", "path": path})),
            ("list_dir", json!({"path": path})),
            ("glob", json!({"pattern": "*", "path": path})),
        ] {
            let run = unrestricted(&ctx, tool, args).await;
            assert!(
                run.result.is_error,
                "{tool} {path:?}: {}",
                run.result.content
            );
            assert!(
                !run.result.content.contains("outside secret")
                    && !run.result.content.contains("out.txt\n"),
                "{tool} {path:?} reached the outside folder: {}",
                run.result.content
            );
        }
    }
}

#[tokio::test]
async fn a_list_dir_tree_does_not_follow_a_link_out_of_the_project() {
    let (project, outside, ctx) = project_and_outside();
    std::fs::create_dir_all(outside.path().join("nested").join("below")).expect("mkdir");
    std::fs::write(outside.path().join("nested").join("more.txt"), "x").expect("write");
    std::fs::write(project.path().join("sub").join("in.txt"), "x").expect("write");
    // A link at each level the tree shows.
    crate::test_support::junction(&project.path().join("dir-link"), outside.path());
    crate::test_support::junction(&project.path().join("sub").join("up"), outside.path());
    crate::test_support::junction(
        &project.path().join("sub").join("deeper").join("out"),
        outside.path(),
    );
    for path in [".", "sub"] {
        let run = unrestricted(&ctx, "list_dir", json!({"path": path, "depth": 3})).await;
        let tree = &run.result.content;
        assert!(!run.result.is_error, "{tree}");
        for outside_name in ["out.txt", "nested", "below", "more.txt"] {
            assert!(
                !tree.contains(outside_name),
                "the tree of {path} followed a link to {outside_name}: {tree}"
            );
        }
        assert!(tree.contains("deeper/ (0 files)"), "{tree}");
    }
    let run = unrestricted(&ctx, "list_dir", json!({"depth": 3})).await;
    assert!(
        run.result.content.contains("sub/ (1 file)"),
        "a link is not counted as a file: {}",
        run.result.content
    );
    // Pointed at the link itself, the tree is refused like any listing.
    let run = unrestricted(&ctx, "list_dir", json!({"path": "dir-link", "depth": 3})).await;
    assert!(run.result.is_error, "{}", run.result.content);
}

#[tokio::test]
async fn a_list_dir_tree_names_no_secret_or_denied_path_at_any_level() {
    let project = tempfile::tempdir().expect("project");
    for file in [
        "customers.sqlite",
        "private/a.txt",
        "src/main.rs",
        "src/private/b.txt",
        "src/private/inner/c.txt",
        "src/data/customers.sqlite",
        "src/data/readme.md",
        "src/keys/server.pem",
        "src/keys/id_rsa",
        "src/app/private/d.txt",
        "src/app/vault/secrets.sqlite",
    ] {
        let path = project.path().join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "needle\n").expect("write");
    }
    let mut ctx = ToolContext::new(project.path());
    ctx.workspace.denied =
        workspace::deny_globs(&["private".to_owned(), "*.sqlite".to_owned()]).expect("compiles");
    let run = unrestricted(&ctx, "list_dir", json!({"depth": 3})).await;
    // Without the two delimiter lines every tool result is wrapped in.
    let tree: Vec<&str> = run
        .result
        .content
        .lines()
        .filter(|line| !line.contains("untrusted-data"))
        .collect();
    assert_eq!(
        tree,
        [
            "src/ (1 file)",
            "  app/ (0 files)",
            "    vault/ (0 files)",
            "  data/ (1 file)",
            "  keys/ (0 files)",
        ],
        "a denied folder is not named and a denied or secret file is not counted"
    );
    // The same from a junction with another name, which is the folder itself.
    crate::test_support::junction(&project.path().join("alias"), &project.path().join("src"));
    let run = unrestricted(&ctx, "list_dir", json!({"path": "alias", "depth": 3})).await;
    for denied in ["private", "inner", "sqlite", "pem", "id_rsa"] {
        assert!(
            !run.result.content.contains(denied),
            "the tree named {denied}: {}",
            run.result.content
        );
    }
}
