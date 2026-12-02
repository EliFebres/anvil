//! Creating anvil's own files and folders.
//!
//! The only files anvil writes are the session logs under the policy's
//! `[logs] dir`. A new file or folder inherits the access list of the
//! folder it is created in, so who may read the logs is decided by the
//! administrator who creates that folder. Nothing here changes an access
//! list. Every file anvil stores data in is created through this module,
//! so there is one place to look.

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

/// Opens a file for appending, creating it and its folder.
///
/// # Arguments
///
/// * `path` - The file.
///
/// # Returns
///
/// The file, positioned at the end.
///
/// # Errors
///
/// When the folder or file cannot be created.
pub fn open_append(path: impl AsRef<Path>) -> std::io::Result<File> {
    let path = path.as_ref();
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_dir_all(parent)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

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

    #[test]
    fn a_file_and_its_folders_are_created_and_appended_to() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut log = open_append(dir.path().join("c").join("log")).expect("open");
        log.write_all(b"x").expect("append");
        drop(log);
        let mut log = open_append(dir.path().join("c").join("log")).expect("reopen");
        log.write_all(b"y").expect("append");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("c").join("log")).expect("read"),
            "xy"
        );
    }
}
