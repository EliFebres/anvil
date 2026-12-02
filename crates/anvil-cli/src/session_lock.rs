//! The liveness lock of a session folder: a running session holds it, so
//! retention pruning can tell a live session from one whose process is gone.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// The lock file a running session holds inside its folder.
pub const LOCK_FILE: &str = "status.lock";

/// The lock a running session holds on its folder. The operating system
/// releases it when the process ends, however it ends.
#[derive(Debug)]
pub struct SessionLock {
    /// `None` when another process already held the lock.
    _lock: Option<File>,
}

impl SessionLock {
    /// Creates the session folder if needed and takes its liveness lock.
    ///
    /// A lock another process already holds is not an error: the session
    /// still runs, it just cannot prove it is alive.
    ///
    /// # Arguments
    ///
    /// * `dir` - The session folder.
    ///
    /// # Returns
    ///
    /// The lock, to keep for the life of the session.
    ///
    /// # Errors
    ///
    /// When the folder or the lock file cannot be created.
    pub fn take(dir: &Path) -> io::Result<Self> {
        anvil_types::private_fs::create_dir_all(dir)?;
        let lock = anvil_types::private_fs::owner_only()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK_FILE))?;
        anvil_types::private_fs::narrow(&lock)?;
        let lock = match lock.try_lock() {
            Ok(()) => Some(lock),
            Err(TryLockError::WouldBlock) => {
                tracing::warn!(dir = %dir.display(), "another process holds this session's lock");
                None
            }
            Err(TryLockError::Error(error)) => return Err(error),
        };
        Ok(Self { _lock: lock })
    }
}

/// Whether nobody holds a session's liveness lock, meaning its process is
/// gone (or never took the lock).
///
/// # Arguments
///
/// * `dir` - The session folder.
///
/// # Returns
///
/// True when the lock file is missing or can be taken.
pub fn lock_is_free(dir: &Path) -> bool {
    let Ok(file) = OpenOptions::new().read(true).open(dir.join(LOCK_FILE)) else {
        return true;
    };
    match file.try_lock_shared() {
        Ok(()) => true,
        Err(TryLockError::WouldBlock) => false,
        // Unreadable lock state: do not call a session dead on a guess.
        Err(TryLockError::Error(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_is_held_while_the_session_lives() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(lock_is_free(dir.path()), "no lock file yet");
        let lock = SessionLock::take(dir.path()).expect("take");
        assert!(!lock_is_free(dir.path()));
        drop(lock);
        assert!(lock_is_free(dir.path()));
    }
}
