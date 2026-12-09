//! A path that names another machine is refused by its spelling, before
//! Windows is asked anything about it: asking would make Windows contact
//! that machine with the user's credentials.

use std::net::TcpListener;
use std::path::Path;
use std::time::{Duration, Instant};

use anvil_types::shell::split_command;
use serde_json::{Value, json};

use super::*;
use crate::provider::types::ToolCall;

/// How long a refusal may take. Contacting a host that does not answer
/// takes Windows many seconds.
const AT_ONCE: Duration = Duration::from_secs(1);

/// A listener on loopback that the paths below name, and its port.
fn listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("address").port();
    (listener, port)
}

/// Every spelling of a path on the listener's host, and of a device,
/// volume or other-drive path.
fn network_paths(root: &Path, port: u16) -> Vec<String> {
    let drive = root
        .to_string_lossy()
        .chars()
        .find(char::is_ascii_alphabetic);
    let other = if drive.is_some_and(|drive| drive.eq_ignore_ascii_case(&'Q')) {
        'R'
    } else {
        'Q'
    };
    vec![
        format!(r"\\127.0.0.1@{port}\DavWWWRoot\x.txt"),
        format!("//127.0.0.1@{port}/DavWWWRoot/x.txt"),
        format!(r"\/127.0.0.1@{port}\DavWWWRoot/x.txt"),
        format!(r"/\127.0.0.1@{port}/DavWWWRoot\x.txt"),
        format!(r"\\?\UNC\127.0.0.1@{port}\DavWWWRoot\x.txt"),
        format!(r"\\.\UNC\127.0.0.1@{port}\DavWWWRoot\x.txt"),
        format!(r"\??\UNC\127.0.0.1@{port}\DavWWWRoot\x.txt"),
        format!("//?/UNC/127.0.0.1@{port}/DavWWWRoot/x.txt"),
        format!(r"\\localhost@{port}\DavWWWRoot\x.txt"),
        r"\\192.0.2.1\share\x.txt".to_owned(),
        r"\\?\UNC\192.0.2.1\share\x.txt".to_owned(),
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\x.txt".to_owned(),
        r"\\?\GLOBALROOT\Device\Mup\192.0.2.1\share\x.txt".to_owned(),
        r"\\.\C:\Windows\win.ini".to_owned(),
        r"\\?\C:\Windows\win.ini".to_owned(),
        r"\??\C:\Windows\win.ini".to_owned(),
        r"\\.\pipe\anvil".to_owned(),
        format!(r"{other}:\x.txt"),
        format!("{other}:/x.txt"),
        format!("{other}:x.txt"),
    ]
}

/// Asserts that nothing connected to the listener.
fn assert_no_connection(listener: &TcpListener) {
    match listener.accept() {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("Windows contacted the host a path named: {other:?}"),
    }
}

/// Every tool that takes a path, aimed at `path`.
fn every_path_tool(path: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("read_file", json!({"path": path})),
        ("grep", json!({"pattern": "x", "path": path})),
        ("glob", json!({"pattern": "*", "path": path})),
        ("list_dir", json!({"path": path})),
        ("outline", json!({"path": path})),
        ("write_file", json!({"path": path, "content": "x"})),
        (
            "replace_lines",
            json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": "a", "new_text": "b"}),
        ),
        ("delete_file", json!({"path": path})),
    ]
}

#[tokio::test]
async fn a_network_or_device_path_is_refused_at_once_and_no_host_is_contacted() {
    let (listener, port) = listener();
    let dir = tempfile::tempdir().expect("project");
    let ctx = ToolContext::new(dir.path());
    let root = workspace::canonical(dir.path());
    let registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Yes)));
    for path in network_paths(&root, port) {
        for (tool, args) in every_path_tool(&path) {
            let call = ToolCall {
                id: "n1".to_owned(),
                name: tool.to_owned(),
                arguments_json: args.to_string(),
            };
            let started = Instant::now();
            let run = registry.execute(&call, &ctx).await;
            let took = started.elapsed();
            assert!(took < AT_ONCE, "{tool} {path} took {took:?}");
            assert!(run.result.is_error, "{tool} {path}");
            assert!(
                [
                    "network or device path",
                    "another drive",
                    "drive's own current folder"
                ]
                .iter()
                .any(|reason| run.result.content.contains(reason)),
                "{tool} {path} was not refused by its spelling: {}",
                run.result.content
            );
        }
        let started = Instant::now();
        assert!(ctx.checked_path(&path, false).is_err(), "{path}");
        assert_eq!(permissions::resolve_path(&root, &path), None, "{path}");
        assert_eq!(ApprovalScope::file(&root, &path), None, "{path}");
        let plan = ApprovedPlan::new(&root, std::slice::from_ref(&path), Vec::new());
        assert!(!plan.names_file(&root, &path), "{path}");
        for command in [
            format!("type \"{path}\""),
            format!("type \"--file={path}\""),
            format!("type \"-f{path}\""),
            format!("type \"a.txt,{path}\""),
            format!("git show \"HEAD:{path}\""),
        ] {
            // A path with a brace does not even split into a command.
            let refused = split_command(&command)
                .map_or(true, |argv| shell::argument_refusal(&ctx, &argv).is_some());
            assert!(refused, "{command} was allowed");
        }
        let took = started.elapsed();
        assert!(took < AT_ONCE, "{path} took {took:?}");
    }
    assert_no_connection(&listener);
}

#[tokio::test]
async fn a_link_to_a_network_path_is_not_followed() {
    let (listener, port) = listener();
    let dir = tempfile::tempdir().expect("project");
    let ctx = ToolContext::new(dir.path());
    let target = format!(r"\\127.0.0.1@{port}\DavWWWRoot\x.txt");
    let folder = format!(r"\\127.0.0.1@{port}\DavWWWRoot");
    let made = crate::test_support::file_symlink(&dir.path().join("link.txt"), Path::new(&target))
        && crate::test_support::dir_symlink(&dir.path().join("share"), Path::new(&folder));
    if crate::test_support::links_must_work() {
        assert!(made, "this machine must be able to create symbolic links");
    }
    if !made {
        println!("skipped: this user may not create symbolic links");
        return;
    }
    let registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Yes)));
    for path in ["link.txt", "share/x.txt", "share", "sub/../share/x.txt"] {
        for (tool, args) in every_path_tool(path) {
            let call = ToolCall {
                id: "n2".to_owned(),
                name: tool.to_owned(),
                arguments_json: args.to_string(),
            };
            let started = Instant::now();
            let run = registry.execute(&call, &ctx).await;
            let took = started.elapsed();
            assert!(took < AT_ONCE, "{tool} {path} took {took:?}");
            assert!(run.result.is_error, "{tool} {path}");
            assert!(
                run.result.content.contains("cannot be resolved safely"),
                "{tool} {path}: {}",
                run.result.content
            );
        }
        let argv = split_command(&format!("type {path}")).expect("splits");
        let started = Instant::now();
        assert!(shell::argument_refusal(&ctx, &argv).is_some(), "{path}");
        assert!(started.elapsed() < AT_ONCE, "{path}");
    }
    // A search of the project passes the links by.
    for (tool, args) in [
        ("grep", json!({"pattern": "x"})),
        ("glob", json!({"pattern": "**/*"})),
        ("list_dir", json!({})),
        ("outline", json!({"path": "."})),
    ] {
        let call = ToolCall {
            id: "n3".to_owned(),
            name: tool.to_owned(),
            arguments_json: args.to_string(),
        };
        let started = Instant::now();
        registry.execute(&call, &ctx).await;
        assert!(started.elapsed() < AT_ONCE, "{tool}");
    }
    let started = Instant::now();
    snapshot::take(&ctx);
    assert!(started.elapsed() < AT_ONCE, "the snapshot followed a link");
    assert_no_connection(&listener);
}

#[test]
fn the_shape_of_a_path_is_judged_without_the_file_system() {
    let root = Path::new(r"\\?\C:\work\project");
    for path in [
        r"\\server\share\x",
        "//server/share/x",
        r"\/server\share",
        r"\\?\C:\work\project\a.txt",
        r"\\.\C:\x",
        r"\??\C:\x",
        r"\\?\UNC\server\share",
        r"\\?\Volume{1}\x",
        r"\\server@80\DavWWWRoot\x",
        r"D:\x",
        "d:/x",
        "C:x",
        "c:",
        "D:",
    ] {
        assert!(workspace::shape_refusal(root, path).is_some(), "{path}");
    }
    for path in [
        "a.txt",
        r"sub\a.txt",
        "sub/a.txt",
        r"..\x",
        r"C:\work\project\a.txt",
        "c:/work/project/a.txt",
        r"C:\Windows\win.ini",
        r"\Windows\win.ini",
        "/x",
        "",
        ".",
    ] {
        assert_eq!(workspace::shape_refusal(root, path), None, "{path}");
    }
    // A project on a share has no drive of its own.
    let share = Path::new(r"\\?\UNC\server\share\project");
    assert!(workspace::shape_refusal(share, r"C:\x").is_some());
    assert_eq!(workspace::shape_refusal(share, "a.txt"), None);
    for (target, followed) in [
        (r"\\?\C:\elsewhere", true),
        (r"\??\C:\elsewhere", true),
        (r"C:\elsewhere", true),
        (r"..\sibling", true),
        ("sub", true),
        (r"\\server\share", false),
        (r"\\?\UNC\server\share", false),
        (r"\??\UNC\server\share", false),
        (r"\\?\Volume{1}\x", false),
        (r"\\?\D:\x", false),
        (r"D:\x", false),
    ] {
        assert_eq!(
            workspace::link_target(root, Path::new(target)).is_some(),
            followed,
            "{target}"
        );
    }
}
