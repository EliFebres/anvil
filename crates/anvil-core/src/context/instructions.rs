//! Finds the one guidance file a project may give the model.
//!
//! The file is `CLAUDE.md` in the project root, or `AGENTS.md` there when
//! there is no `CLAUDE.md`. Nothing else is read: no file in a subfolder,
//! no file outside the project, no file a guidance file names. The text is
//! guidance from an untrusted source, so the loop redacts it and wraps it
//! as untrusted data before it enters the prompt; this module only reads
//! and caps it.

use std::io::Read as _;
use std::path::Path;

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
/// # Arguments
///
/// * `project` - The project root.
///
/// # Returns
///
/// `CLAUDE.md` when the root has one, otherwise `AGENTS.md`; `None` when
/// the root has neither, or the file is empty or cannot be read. A
/// `CLAUDE.md` that exists hides `AGENTS.md` even when it is empty.
pub fn project_instruction(project: &Path) -> Option<ProjectInstruction> {
    let source = if project.join(CLAUDE_FILE).is_file() {
        CLAUDE_FILE
    } else if project.join(AGENTS_FILE).is_file() {
        AGENTS_FILE
    } else {
        return None;
    };
    let text = match read_capped(&project.join(source)) {
        Ok(text) => text,
        Err(error) => {
            tracing::debug!(file = source, %error, "skipping the guidance file");
            return None;
        }
    };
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
        assert_eq!(project_instruction(repo.path()), None);

        write(repo.path(), "AGENTS.md", "agents rules");
        let found = project_instruction(repo.path()).expect("AGENTS.md");
        assert_eq!(found.source, "AGENTS.md");
        assert_eq!(found.text, "agents rules");

        write(repo.path(), "CLAUDE.md", "claude rules");
        let found = project_instruction(repo.path()).expect("CLAUDE.md");
        assert_eq!(found.source, "CLAUDE.md");
        assert_eq!(found.text, "claude rules");
        assert!(!found.text.contains("agents rules"));

        write(repo.path(), "CLAUDE.md", "   \n");
        assert_eq!(
            project_instruction(repo.path()),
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
            project_instruction(repo.path()),
            None,
            "no other name and no other folder counts"
        );
        write(repo.path(), "CLAUDE.md", "root rules\n@docs/extra.md\n");
        let found = project_instruction(repo.path()).expect("CLAUDE.md");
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
        let found = project_instruction(repo.path()).expect("CLAUDE.md");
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
        let exact = project_instruction(repo.path()).expect("CLAUDE.md");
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
        let found = project_instruction(repo.path()).expect("CLAUDE.md");
        assert_eq!(found.text, "ok\u{fffd}!");
    }
}
