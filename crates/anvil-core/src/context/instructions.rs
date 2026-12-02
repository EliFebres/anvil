//! Finds the one guidance file a project may give the model.
//!
//! The file is `CLAUDE.md` in the project root, or `AGENTS.md` there when
//! there is no `CLAUDE.md`. Nothing else is read: no file in a subfolder,
//! no file outside the project, no file a guidance file names, no link
//! and no file the file tools refuse to read. The text is
//! guidance from an untrusted source, so the loop redacts it and wraps it
//! as untrusted data before it enters the prompt; this module only reads
//! and caps it.

use std::io::Read as _;
use std::path::Path;

use crate::tools::ToolContext;

/// The file read first.
pub const CLAUDE_FILE: &str = "CLAUDE.md";

/// The file read when there is no [`CLAUDE_FILE`].
pub const AGENTS_FILE: &str = "AGENTS.md";

/// Most bytes of a guidance file that enter the prompt.
pub const MAX_INSTRUCTION_BYTES: usize = 16 * 1024;

/// A guidance file as read from disk, before it is redacted and wrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInstruction {
    /// The file's name: [`CLAUDE_FILE`] or [`AGENTS_FILE`].
    pub source: String,
    /// Its text, cut at [`MAX_INSTRUCTION_BYTES`] with a note when longer.
    pub text: String,
}

/// Reads the project's guidance file.
///
/// The file goes through the same check as a file tool's read
/// ([`ToolContext::checked_path`]), so a name on the secret list or in the
/// policy's `[files] deny` is not read. On top of that it must be a plain
/// file that is exactly `<project>\CLAUDE.md` or `<project>\AGENTS.md`:
/// a junction or a symbolic link under that name is not followed, even to
/// a file inside the project. A hard link cannot be told from the file.
///
/// # Arguments
///
/// * `ctx` - The project root and the paths the file tools refuse.
///
/// # Returns
///
/// `CLAUDE.md` when the root has one, otherwise `AGENTS.md`; `None` when
/// the root has neither, or the file is empty, refused or cannot be read.
/// A `CLAUDE.md` that exists hides `AGENTS.md` even when it is empty, a
/// link or refused.
pub fn project_instruction(ctx: &ToolContext) -> Option<ProjectInstruction> {
    let root = crate::tools::workspace::canonical(&ctx.cwd);
    let source = [CLAUDE_FILE, AGENTS_FILE].into_iter().find(|name| {
        std::fs::symlink_metadata(ctx.cwd.join(name))
            .is_ok_and(|meta| meta.is_file() || meta.file_type().is_symlink())
    })?;
    let path = ctx.cwd.join(source);
    let plain_file = std::fs::symlink_metadata(&path)
        .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink());
    let resolved = crate::tools::permissions::resolve_path(&root, source)?;
    let in_place = resolved.parent() == Some(root.as_path())
        && resolved
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(source));
    if !plain_file || !in_place || ctx.checked_path(source, false).is_err() {
        return None;
    }
    let text = read_capped(&path).ok()?;
    (!text.trim().is_empty()).then(|| ProjectInstruction {
        source: source.to_owned(),
        text,
    })
}

/// Reads at most [`MAX_INSTRUCTION_BYTES`] of a file as text, with a note
/// when the file is longer. Bytes that are not UTF-8 are replaced.
fn read_capped(path: &Path) -> std::io::Result<String> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    // One byte more than the cap shows whether the file is longer.
    file.take(MAX_INSTRUCTION_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > MAX_INSTRUCTION_BYTES;
    bytes.truncate(MAX_INSTRUCTION_BYTES);
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        text.push_str(&format!(
            "\n\n[truncated: only the first {MAX_INSTRUCTION_BYTES} bytes of this file are shown]"
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    #[test]
    fn agents_md_is_used_only_without_claude_md() {
        let repo = tempfile::tempdir().expect("repo");
        assert_eq!(project_instruction(&ToolContext::new(repo.path())), None);

        write(repo.path(), "AGENTS.md", "agents rules");
        let found = project_instruction(&ToolContext::new(repo.path())).expect("AGENTS.md");
        assert_eq!(found.source, "AGENTS.md");
        assert_eq!(found.text, "agents rules");

        write(repo.path(), "CLAUDE.md", "claude rules");
        let found = project_instruction(&ToolContext::new(repo.path())).expect("CLAUDE.md");
        assert_eq!(found.source, "CLAUDE.md");
        assert_eq!(found.text, "claude rules");
        assert!(!found.text.contains("agents rules"));

        write(repo.path(), "CLAUDE.md", "   \n");
        assert_eq!(
            project_instruction(&ToolContext::new(repo.path())),
            None,
            "an empty CLAUDE.md adds nothing and still hides AGENTS.md"
        );
    }

    #[test]
    fn only_the_file_in_the_project_root_is_read() {
        let repo = tempfile::tempdir().expect("repo");
        write(repo.path(), "ANVIL.md", "anvil rules");
        write(repo.path(), ".claude/CLAUDE.md", "dot claude rules");
        write(repo.path(), ".anvil/ANVIL.md", "dot anvil rules");
        write(repo.path(), "crates/a/CLAUDE.md", "nested rules");
        write(repo.path(), "crates/a/AGENTS.md", "nested agents");
        write(repo.path(), "docs/extra.md", "imported rules");
        assert_eq!(
            project_instruction(&ToolContext::new(repo.path())),
            None,
            "no other name and no other folder counts"
        );
        write(repo.path(), "CLAUDE.md", "root rules\n@docs/extra.md\n");
        let found = project_instruction(&ToolContext::new(repo.path())).expect("CLAUDE.md");
        assert_eq!(
            found.text, "root rules\n@docs/extra.md\n",
            "a line that names another file stays a line of text"
        );
        assert!(!found.text.contains("imported rules"));
    }

    #[test]
    fn a_long_file_is_cut_with_a_note() {
        let repo = tempfile::tempdir().expect("repo");
        write(
            repo.path(),
            "CLAUDE.md",
            &"x".repeat(MAX_INSTRUCTION_BYTES + 500),
        );
        let found = project_instruction(&ToolContext::new(repo.path())).expect("CLAUDE.md");
        assert!(found.text.starts_with(&"x".repeat(MAX_INSTRUCTION_BYTES)));
        assert!(
            found
                .text
                .ends_with("[truncated: only the first 16384 bytes of this file are shown]"),
            "{}",
            &found.text[found.text.len() - 80..]
        );
        assert!(found.text.len() < MAX_INSTRUCTION_BYTES + 100);

        write(repo.path(), "CLAUDE.md", &"y".repeat(MAX_INSTRUCTION_BYTES));
        let exact = project_instruction(&ToolContext::new(repo.path())).expect("CLAUDE.md");
        assert_eq!(
            exact.text.len(),
            MAX_INSTRUCTION_BYTES,
            "no note at the cap"
        );
    }

    #[test]
    fn a_file_that_is_not_utf8_is_read_with_replacements() {
        let repo = tempfile::tempdir().expect("repo");
        std::fs::write(repo.path().join("CLAUDE.md"), [b'o', b'k', 0xff, b'!']).expect("write");
        let found = project_instruction(&ToolContext::new(repo.path())).expect("CLAUDE.md");
        assert_eq!(found.text, "ok\u{fffd}!");
    }

    #[test]
    fn a_guidance_file_that_is_a_link_or_a_refused_path_is_not_read() {
        use crate::test_support::{file_symlink, junction, links_must_work};
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("secret.txt"), "outside secret").expect("write");

        // A junction named like the file is a folder, and is not followed.
        let repo = tempfile::tempdir().expect("repo");
        junction(&repo.path().join("CLAUDE.md"), outside.path());
        write(repo.path(), "AGENTS.md", "agents rules");
        assert_eq!(project_instruction(&ToolContext::new(repo.path())), None);

        // A file the policy's [files] deny lists is not read as guidance.
        let repo = tempfile::tempdir().expect("repo");
        write(repo.path(), "CLAUDE.md", "denied rules");
        let mut ctx = ToolContext::new(repo.path());
        ctx.workspace.denied =
            crate::tools::workspace::deny_globs(&["/CLAUDE.md".to_owned()]).expect("compiles");
        assert_eq!(project_instruction(&ctx), None);

        let mut made = true;
        for (name, target) in [
            ("CLAUDE.md", outside.path().join("secret.txt")),
            ("AGENTS.md", outside.path().join("secret.txt")),
        ] {
            let repo = tempfile::tempdir().expect("repo");
            made &= file_symlink(&repo.path().join(name), &target);
            if made {
                assert_eq!(
                    project_instruction(&ToolContext::new(repo.path())),
                    None,
                    "{name} is a link out of the project"
                );
            }
        }
        // A link to a file inside the project is not the guidance file
        // either: what it reaches could be a secret under another name.
        let repo = tempfile::tempdir().expect("repo");
        write(repo.path(), ".env", "KEY=inside secret");
        write(repo.path(), "notes.md", "other text");
        made &= file_symlink(&repo.path().join("CLAUDE.md"), &repo.path().join(".env"));
        made &= file_symlink(
            &repo.path().join("AGENTS.md"),
            &repo.path().join("notes.md"),
        );
        if made {
            assert_eq!(project_instruction(&ToolContext::new(repo.path())), None);
            std::fs::remove_file(repo.path().join("CLAUDE.md")).expect("remove");
            assert_eq!(
                project_instruction(&ToolContext::new(repo.path())),
                None,
                "AGENTS.md is a link too"
            );
        }
        if links_must_work() {
            assert!(made, "this machine must be able to create symbolic links");
        }
        if !made {
            println!("skipped: this user may not create symbolic links; the junction ran");
        }
    }
}
