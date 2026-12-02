//! Creating anvil's own files and folders.
//!
//! A new file or folder inherits the access list of the folder it is
//! created in, which for a folder under the user's profile is already
//! limited to the user, SYSTEM and Administrators. Nothing here changes an
//! access list; `anvil doctor` checks the access lists of `~/.anvil` and
//! the project's `.anvil` instead ([`crate::policy::ownership::check_private`]).
//! Every file anvil stores data in is created through this module, so
//! there is one place to look.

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

/// Writes a whole file, creating its folder.
///
/// # Arguments
///
/// * `path` - The file.
/// * `bytes` - Its new contents.
///
/// # Errors
///
/// When the folder or file cannot be written.
pub fn write(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn files_and_folders_are_created_with_their_contents() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a").join("b").join("f.txt");
        write(&file, b"one").expect("write");
        write(&file, b"two").expect("rewrite");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "two");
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
