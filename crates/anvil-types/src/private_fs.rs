//! Creating anvil's own files and folders.
//!
//! A session writes one kind of file: its log under the policy's
//! `[logs] dir`. `anvil setup`, which an administrator runs, writes one
//! more: the policy file it was asked for ([`write`]). A new file or
//! folder inherits the access list of the folder it is created in, so who
//! may read the logs is decided by the administrator who creates that
//! folder. Nothing here changes an access list. Every file anvil creates
//! for itself is created through this module, so there is one place to
//! look.

use std::fs::{File, OpenOptions};
use std::path::Path;

/// Creates a folder and its missing parents.
///
/// # Arguments
///
/// * `dir` - The folder.
///
/// # Errors
///
/// When a folder cannot be created.
pub fn create_dir_all(dir: impl AsRef<Path>) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// Creates a session's log file, and its folder, for appending.
///
/// The file must not exist yet: a session never continues a file that
/// something else put there. While it is open, other programs may read it
/// but not write, rename or delete it.
///
/// # Arguments
///
/// * `path` - The file.
///
/// # Returns
///
/// The new, empty file.
///
/// # Errors
///
/// When the folder cannot be created, or the file exists already or
/// cannot be created.
pub fn create_log(path: impl AsRef<Path>) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_SHARE_READ: u32 = 0x1;
    let path = path.as_ref();
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create_new(true)
        .append(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

/// Proves that a new file can be added to a folder and appended to, as a
/// session does with its log, and leaves nothing behind.
///
/// The probe file is opened so that Windows deletes it when it is closed.
/// The right to delete comes with creating the file, so this also works
/// in a folder where users may add files but not change or delete them.
///
/// # Arguments
///
/// * `dir` - The folder, which must exist.
/// * `name` - The probe file's name; it must not exist.
///
/// # Errors
///
/// When the file cannot be created or appended to.
pub fn probe(dir: impl AsRef<Path>, name: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_APPEND_DATA: u32 = 0x4;
    const DELETE: u32 = 0x1_0000;
    const SYNCHRONIZE: u32 = 0x10_0000;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let mut file = OpenOptions::new()
        // The standard library wants a write mode named before it creates
        // a file; `access_mode` then states the exact rights asked for.
        .append(true)
        .create_new(true)
        .access_mode(FILE_APPEND_DATA | DELETE | SYNCHRONIZE)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(dir.as_ref().join(name))?;
    file.write_all(b"anvil probe\n")?;
    file.write_all(b"appended\n")?;
    file.flush()
}

/// Writes a whole file, replacing one that exists. Only `anvil setup`
/// calls this, for the policy file an administrator asked it to write.
///
/// # Arguments
///
/// * `path` - The file.
/// * `text` - Its contents.
///
/// # Errors
///
/// When the file cannot be written.
pub fn write(path: impl AsRef<Path>, text: &str) -> std::io::Result<()> {
    std::fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn a_probe_adds_a_file_appends_to_it_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().expect("tempdir");
        probe(dir.path(), "probe.tmp").expect("the folder takes a file");
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("list").count(),
            0,
            "the probe file is gone"
        );
        assert!(probe(dir.path().join("missing"), "probe.tmp").is_err());
        write(dir.path().join("p.toml"), "version = 2\n").expect("write");
        write(dir.path().join("p.toml"), "version = 3\n").expect("replace");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("p.toml")).expect("read"),
            "version = 3\n"
        );
    }

    #[test]
    fn a_log_file_is_created_once_and_nothing_else_writes_it_while_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("day").join("s.jsonl");
        let mut log = create_log(&path).expect("create");
        log.write_all(b"x\n").expect("append");
        assert_eq!(
            create_log(&path).expect_err("exists").kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert!(
            OpenOptions::new().append(true).open(&path).is_err(),
            "no second writer while the session holds the file"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("readers may read"),
            "x\n"
        );
    }
}
