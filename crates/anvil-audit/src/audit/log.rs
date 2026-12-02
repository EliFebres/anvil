//! Appending sealed records to a session's log file.
//!
//! A session's log is one file under the policy's `[logs] dir`
//! ([`session_log_path`]). The log is always required: a file that cannot
//! be opened fails before the session does anything, and after a failed
//! write nothing more is written and the caller ends the session.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Local, Utc};

use super::chain::{AuditError, GENESIS, Identity, RecordBody, seal, verify};
use super::event::AuditEvent;

/// The file a session's records are written to.
///
/// # Arguments
///
/// * `logs_dir` - The policy's `[logs] dir`.
/// * `started` - When the session started, in local time.
/// * `user` - The operating system user, from `USERNAME`.
/// * `session` - The session id.
///
/// # Returns
///
/// `<logs_dir>\<YYYY-MM-DD>\<HHMMSS>-<user>-<session>.jsonl`, with every
/// character of `user` and `session` outside `[A-Za-z0-9._-]` replaced by
/// `_`, so neither can name another folder.
pub fn session_log_path(
    logs_dir: &Path,
    started: DateTime<Local>,
    user: &str,
    session: &str,
) -> PathBuf {
    let safe = |text: &str| -> String {
        text.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    logs_dir
        .join(started.format("%Y-%m-%d").to_string())
        .join(format!(
            "{}-{}-{}.jsonl",
            started.format("%H%M%S"),
            safe(user),
            safe(session)
        ))
}

/// One session's log. Appends are serialized, so records from the event
/// tap and the permission check interleave in one chain.
pub struct AuditLog {
    /// Fixed for the session.
    session: String,
    /// Fixed for the session.
    identity: Identity,
    /// The file and the position in the chain.
    state: Mutex<State>,
}

/// Where records are written, with the path named in errors.
pub type Sink = (PathBuf, Box<dyn Write + Send>);

/// One place records go, and what its file must still look like.
struct Output {
    /// The path named in errors and checked before each write.
    path: PathBuf,
    /// The writer.
    writer: Box<dyn Write + Send>,
    /// The file as this log left it; `None` for a writer that is not a file.
    expected: Option<Expected>,
}

/// What a log file must look like before the next record is appended.
struct Expected {
    /// Its length: every byte this log wrote and nothing else.
    len: u64,
}

impl Expected {
    /// Records what an open file looks like now.
    fn of(file: &File, path: &Path) -> Result<Self, AuditError> {
        let meta = file
            .metadata()
            .map_err(|error| AuditError::io(path, &error))?;
        Ok(Self { len: meta.len() })
    }

    /// Why the file at `path` is no longer the one this log writes, if it
    /// is not.
    fn changed(&self, path: &Path) -> Option<String> {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) => return Some(format!("the file is gone ({error})")),
        };
        (meta.len() != self.len).then(|| {
            format!(
                "it is {} bytes where this log wrote {}: something else changed it",
                meta.len(),
                self.len
            )
        })
    }
}

/// What changes as records are appended.
struct State {
    /// Where records go.
    outputs: Vec<Output>,
    /// The next record's `seq`.
    seq: u64,
    /// The last record's hash.
    prev: String,
    /// The first failed write, which stops the log.
    failure: Option<String>,
}

impl AuditLog {
    /// Opens or creates a session's log file, so a log that cannot be
    /// written fails before the session does anything.
    ///
    /// A file that already holds records is verified and continued from
    /// its last record.
    ///
    /// # Arguments
    ///
    /// * `session` - The session id.
    /// * `identity` - Who and what produces the records.
    /// * `path` - The file; see [`session_log_path`].
    ///
    /// # Returns
    ///
    /// The log.
    ///
    /// # Errors
    ///
    /// [`AuditError::Io`] when a folder or the file cannot be created,
    /// read or opened, and [`AuditError::Broken`] when the existing file
    /// does not verify.
    pub fn open(session: &str, identity: Identity, path: &Path) -> Result<Self, AuditError> {
        let mut seq = 0;
        let mut prev = GENESIS.to_owned();
        let text = read_existing(path)?;
        if !text.is_empty() {
            let verified = verify(&text)?;
            seq = u64::try_from(verified.records.len()).unwrap_or(u64::MAX);
            prev = verified.last_hash().to_owned();
        }
        Ok(Self {
            session: session.to_owned(),
            identity,
            state: Mutex::new(State {
                outputs: vec![open_output(path)?],
                seq,
                prev,
                failure: None,
            }),
        })
    }

    /// A log over writers that are not necessarily files, starting a new
    /// chain. Tests use it to make a write fail on purpose.
    ///
    /// # Arguments
    ///
    /// * `session` - The session id.
    /// * `identity` - Who and what produces the records.
    /// * `sinks` - Where records go, each with the path errors name.
    ///
    /// # Returns
    ///
    /// The log.
    pub fn with_sinks(session: &str, identity: Identity, sinks: Vec<Sink>) -> Self {
        Self {
            session: session.to_owned(),
            identity,
            state: Mutex::new(State {
                outputs: sinks
                    .into_iter()
                    .map(|(path, writer)| Output {
                        path,
                        writer,
                        expected: None,
                    })
                    .collect(),
                seq: 0,
                prev: GENESIS.to_owned(),
                failure: None,
            }),
        }
    }

    /// The first failed write, if any.
    ///
    /// # Returns
    ///
    /// Its message.
    pub fn failure(&self) -> Option<String> {
        self.lock().failure.clone()
    }

    /// Appends one record.
    ///
    /// Before writing, each file must still be the one this log opened,
    /// with exactly the bytes it wrote: a file that was removed, replaced,
    /// cut or appended to by something else is a failed write.
    ///
    /// # Arguments
    ///
    /// * `agent` - Who acted; `main`.
    /// * `event` - What happened.
    ///
    /// # Errors
    ///
    /// The first write error. Every later call fails with
    /// [`AuditError::Stopped`] and writes nothing.
    pub fn append(&self, agent: &str, event: AuditEvent) -> Result<(), AuditError> {
        let mut state = self.lock();
        if let Some(detail) = &state.failure {
            return Err(AuditError::Stopped {
                detail: detail.clone(),
            });
        }
        let body = RecordBody {
            seq: state.seq,
            ts: Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            session: self.session.clone(),
            agent: agent.to_owned(),
            user: self.identity.user.clone(),
            host: self.identity.host.clone(),
            version: self.identity.version.clone(),
            commit: self.identity.commit.clone(),
            binary_sha256: self.identity.binary_sha256.clone(),
            policy: self.identity.policy.clone(),
            event,
            prev: state.prev.clone(),
        };
        let (mut line, hash) = seal(&body)?;
        line.push('\n');
        let mut first_error = None;
        for output in &mut state.outputs {
            if let Err(error) = output.write(&line) {
                first_error.get_or_insert(error);
            }
        }
        state.seq += 1;
        state.prev = hash;
        match first_error {
            None => Ok(()),
            Some(error) => {
                if state.failure.is_none() {
                    state.failure = Some(error.to_string());
                }
                Err(error)
            }
        }
    }

    /// The state, even after a panic elsewhere poisoned the lock.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Output {
    /// Checks the file is still this log's, then writes one line to it.
    fn write(&mut self, line: &str) -> Result<(), AuditError> {
        if let Some(expected) = &self.expected
            && let Some(reason) = expected.changed(&self.path)
        {
            return Err(AuditError::Io {
                path: self.path.clone(),
                detail: reason,
            });
        }
        self.writer
            .write_all(line.as_bytes())
            .and_then(|()| self.writer.flush())
            .map_err(|error| AuditError::io(self.path.as_path(), &error))?;
        if let Some(expected) = &mut self.expected {
            expected.len += u64::try_from(line.len()).unwrap_or(u64::MAX);
        }
        Ok(())
    }
}

/// A file's text, or nothing when it does not exist.
fn read_existing(path: &Path) -> Result<String, AuditError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(AuditError::io(path, &error)),
    }
}

/// Opens a log file for appending and records what it looks like.
fn open_output(path: &Path) -> Result<Output, AuditError> {
    let file = open_append(path)?;
    let expected = Expected::of(&file, path)?;
    Ok(Output {
        path: path.to_path_buf(),
        writer: Box::new(file),
        expected: Some(expected),
    })
}

/// Opens a file for appending, creating it and its folders.
///
/// Other programs may read the file while it is open but not write,
/// rename or delete it.
fn open_append(path: &Path) -> Result<File, AuditError> {
    if let Some(parent) = path.parent() {
        anvil_types::private_fs::create_dir_all(parent)
            .map_err(|error| AuditError::io(parent, &error))?;
    }
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_SHARE_READ: u32 = 0x1;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|error| AuditError::io(path, &error))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::*;

    fn identity() -> Identity {
        Identity {
            user: "u".to_owned(),
            host: "h".to_owned(),
            version: "0.0.0".to_owned(),
            commit: "unknown".to_owned(),
            binary_sha256: "unknown".to_owned(),
            policy: "sha256:0".to_owned(),
        }
    }

    fn end(outcome: &str) -> AuditEvent {
        AuditEvent::SessionEnd {
            outcome: outcome.to_owned(),
        }
    }

    #[test]
    fn the_log_file_is_named_by_local_date_time_user_and_session() {
        let started = Local
            .with_ymd_and_hms(2026, 3, 9, 7, 5, 2)
            .single()
            .expect("a local time");
        let path = session_log_path(Path::new(r"C:\logs"), started, "dev.one", "01ABC");
        assert_eq!(
            path,
            PathBuf::from(r"C:\logs\2026-03-09\070502-dev.one-01ABC.jsonl")
        );
        let odd = session_log_path(Path::new(r"C:\logs"), started, r"CORP\a b/..", "s:1");
        assert_eq!(
            odd,
            PathBuf::from(r"C:\logs\2026-03-09\070502-CORP_a_b_..-s_1.jsonl"),
            "a user name cannot name another folder"
        );
        assert_eq!(odd.parent(), path.parent());
    }

    #[test]
    fn records_reach_the_file_and_a_reopened_log_continues_the_chain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("2026-01-01").join("s.jsonl");
        let log = AuditLog::open("s1", identity(), &path).expect("open");
        log.append("main", end("a")).expect("append");
        log.append("main", end("b")).expect("append");
        drop(log);
        let log = AuditLog::open("s1", identity(), &path).expect("reopen");
        log.append("main", end("c")).expect("append");
        let text = std::fs::read_to_string(&path).expect("read");
        let verified = verify(&text).expect("intact");
        assert_eq!(verified.records.len(), 3);
        assert_eq!(verified.records[2].body.seq, 2);
    }

    #[test]
    fn every_record_names_who_where_what_and_when_in_utc() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.jsonl");
        let identity = Identity {
            user: "dev".to_owned(),
            host: "ws-17".to_owned(),
            version: "1.2.3".to_owned(),
            commit: "abc123".to_owned(),
            binary_sha256: "b".repeat(64),
            policy: "p".repeat(64),
        };
        let log = AuditLog::open("s1", identity.clone(), &path).expect("open");
        log.append("main", end("done")).expect("append");
        let text = std::fs::read_to_string(&path).expect("read");
        let record = &verify(&text).expect("intact").records[0].body;
        assert_eq!(record.seq, 0);
        assert_eq!(record.session, "s1");
        assert_eq!(record.agent, "main");
        assert_eq!(record.user, identity.user);
        assert_eq!(record.host, identity.host);
        assert_eq!(record.version, identity.version);
        assert_eq!(record.commit, identity.commit);
        assert_eq!(record.binary_sha256, identity.binary_sha256);
        assert_eq!(record.policy, identity.policy);
        assert_eq!(record.event.tag(), "session_end");
        let ts = chrono::DateTime::parse_from_rfc3339(&record.ts).expect("an RFC 3339 time");
        assert_eq!(ts.offset().local_minus_utc(), 0, "UTC: {}", record.ts);
        assert!(
            record.ts.ends_with('Z') && record.ts.len() == "2026-01-01T00:00:00.000Z".len(),
            "millisecond precision with a Z suffix: {}",
            record.ts
        );
    }

    #[test]
    fn a_log_refuses_to_continue_a_broken_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, "not a record\n").expect("write");
        assert!(matches!(
            AuditLog::open("s1", identity(), &path),
            Err(AuditError::Broken { line: 1, .. })
        ));
    }

    /// A writer that fails every write.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("disk full"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_log_stops_after_the_first_failed_write() {
        let log = AuditLog::with_sinks(
            "s1",
            identity(),
            vec![(PathBuf::from("log"), Box::new(Broken))],
        );
        assert!(matches!(
            log.append("main", end("a")),
            Err(AuditError::Io { .. })
        ));
        assert!(log.failure().is_some_and(|f| f.contains("disk full")));
        assert!(matches!(
            log.append("main", end("b")),
            Err(AuditError::Stopped { .. })
        ));
    }

    #[test]
    fn a_folder_that_cannot_be_created_fails_the_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").expect("write");
        assert!(matches!(
            AuditLog::open("s1", identity(), &blocker.join("day").join("s.jsonl")),
            Err(AuditError::Io { .. })
        ));
    }

    #[test]
    fn a_removed_or_replaced_log_file_fails_the_next_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.jsonl");
        let log = AuditLog::open("s1", identity(), &path).expect("open");
        log.append("main", end("a")).expect("append");
        // Where the operating system refuses the change while the log is
        // open, that refusal is the protection; otherwise the next write fails.
        if std::fs::remove_file(&path).is_ok() {
            assert!(
                log.append("main", end("b")).is_err(),
                "a removed file is noticed"
            );
            assert!(log.failure().is_some());
        }
        let path = dir.path().join("t").join("s.jsonl");
        let log = AuditLog::open("s2", identity(), &path).expect("open");
        log.append("main", end("a")).expect("append");
        if std::fs::write(&path, "").is_ok() {
            assert!(
                log.append("main", end("b")).is_err(),
                "a truncated file is noticed"
            );
        }
        let replacement = dir.path().join("t").join("other");
        std::fs::write(&replacement, std::fs::read(&path).unwrap_or_default()).expect("copy");
        if std::fs::rename(&replacement, &path).is_ok() {
            assert!(
                log.append("main", end("c")).is_err(),
                "a replaced file is noticed"
            );
        }
    }
}
