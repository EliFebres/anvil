//! Appending sealed records to a session's log file.
//!
//! A session's log is one new file under the policy's `[logs] dir`
//! ([`session_log_path`]). The log is always required: a file that cannot
//! be created fails before the session does anything, and after a failed
//! write nothing more is written and the caller ends the session.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Local};

use super::chain::{GENESIS, LogError, seal};
use super::record::{LogEvent, LogRecord};
use crate::guard::DataGuard;

/// The file a session's records are written to.
///
/// # Arguments
///
/// * `logs_dir` - The policy's `[logs] dir`.
/// * `started` - When the session started, in local time. A session that
///   runs past midnight stays in the file this names.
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
    logs_dir
        .join(started.format("%Y-%m-%d").to_string())
        .join(format!(
            "{}{}",
            started.format("%H%M%S"),
            name_tail(user, session)
        ))
}

/// A user or session name as a file name holds it: every character
/// outside `[A-Za-z0-9._-]` replaced by `_`.
fn safe_in_a_name(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// What follows the time in a log's file name: `-<user>-<session>.jsonl`.
fn name_tail(user: &str, session: &str) -> String {
    format!(
        "-{}-{}.jsonl",
        safe_in_a_name(user),
        safe_in_a_name(session)
    )
}

/// Why a log's file name does not belong to its records, if it does not.
///
/// A log is written to `<HHMMSS>-<user>-<session>.jsonl`. A verified
/// chain under the name of another user or another session is a copy or
/// a renamed file, and whoever collects logs by name would file it under
/// the wrong person.
///
/// # Arguments
///
/// * `path` - The log file.
/// * `user` - The user of the log's records.
/// * `session` - The session of the log's records.
///
/// # Returns
///
/// The reason, or `None` when the name is six digits followed by the
/// user and the session of the records.
pub fn file_name_refusal(path: &Path, user: &str, session: &str) -> Option<String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tail = name_tail(user, session);
    let named_for_them = name
        .strip_suffix(tail.as_str())
        .is_some_and(|time| time.len() == 6 && time.bytes().all(|digit| digit.is_ascii_digit()));
    (!named_for_them).then(|| {
        format!(
            "the file name is not `<HHMMSS>{tail}`, the name of a log of user `{user}` and session `{session}`, whose lines it holds: the file was renamed, or the lines were copied into it"
        )
    })
}

/// One session's log. Appends are serialized, so the lines of one session
/// form one chain in the order they were written.
pub struct SessionLog {
    /// The session id, on every line.
    session: String,
    /// The user, on every line.
    user: String,
    /// The machine, on every line.
    host: String,
    /// Redacts every text before it is written.
    guard: DataGuard,
    /// The file and the position in the chain.
    state: Mutex<State>,
}

/// What changes as lines are appended.
struct State {
    /// The path named in errors and checked before each write.
    path: PathBuf,
    /// Where lines go.
    writer: Box<dyn Write + Send>,
    /// How many bytes the file must hold before the next write: every
    /// byte this log wrote and nothing else. `None` for a writer that is
    /// not a file.
    expected_len: Option<u64>,
    /// The next line's `sequence`.
    sequence: u64,
    /// The last line's hash.
    previous_hash: String,
    /// The first failed write, which stops the log.
    failure: Option<String>,
}

impl SessionLog {
    /// Creates a session's log file, so a log that cannot be written
    /// fails before the session does anything.
    ///
    /// # Arguments
    ///
    /// * `path` - The file; see [`session_log_path`]. It must not exist.
    /// * `session` - The session id.
    /// * `user` - The operating system user.
    /// * `host` - The machine.
    /// * `guard` - The session's redactor. Every text of every line
    ///   passes it before it is written, these three names included.
    ///
    /// # Returns
    ///
    /// The log, with nothing written yet.
    ///
    /// # Errors
    ///
    /// [`LogError::Io`] when a folder or the file cannot be created, or
    /// the file exists already.
    pub fn create(
        path: &Path,
        session: &str,
        user: &str,
        host: &str,
        guard: DataGuard,
    ) -> Result<Self, LogError> {
        let io = |error: std::io::Error| LogError::io(path, &error);
        let file: File = anvil_types::private_fs::create_log(path).map_err(io)?;
        let len = file.metadata().map_err(io)?.len();
        let mut log = Self::over(
            path.to_path_buf(),
            Box::new(file),
            session,
            user,
            host,
            guard,
        );
        log.state_mut().expected_len = Some(len);
        Ok(log)
    }

    /// A log over a writer that is not necessarily a file. Tests use it
    /// to make a write fail on purpose.
    ///
    /// # Arguments
    ///
    /// * `path` - The path errors name.
    /// * `writer` - Where lines go.
    /// * `session` - The session id.
    /// * `user` - The operating system user.
    /// * `host` - The machine.
    /// * `guard` - The session's redactor.
    ///
    /// # Returns
    ///
    /// The log.
    pub fn over(
        path: PathBuf,
        writer: Box<dyn Write + Send>,
        session: &str,
        user: &str,
        host: &str,
        guard: DataGuard,
    ) -> Self {
        Self {
            session: guard.scrub(session),
            user: guard.scrub(user),
            host: guard.scrub(host),
            guard,
            state: Mutex::new(State {
                path,
                writer,
                expected_len: None,
                sequence: 1,
                previous_hash: GENESIS.to_owned(),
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

    /// Appends one line, stamped with the local time.
    ///
    /// Every text of the event passes the redactor first. Before writing,
    /// the file must still hold exactly the bytes this log wrote: a file
    /// that was removed, replaced, cut or appended to by something else is
    /// a failed write.
    ///
    /// # Arguments
    ///
    /// * `event` - What happened.
    ///
    /// # Errors
    ///
    /// The first write error. Every later call fails with
    /// [`LogError::Stopped`] and writes nothing.
    pub fn append(&self, event: LogEvent) -> Result<(), LogError> {
        let mut state = self.lock();
        if let Some(detail) = &state.failure {
            return Err(LogError::Stopped {
                detail: detail.clone(),
            });
        }
        self.write(&mut state, event)
    }

    /// Tries to append a session's last line although an earlier write
    /// failed, so a log that can be written again says why it ends.
    ///
    /// The file must still hold exactly what this log wrote, so the line
    /// lands only where it continues the chain; after a write that was cut
    /// short, or on a file that is gone, it fails again and nothing is
    /// written.
    ///
    /// # Arguments
    ///
    /// * `event` - The `session_end` event.
    ///
    /// # Errors
    ///
    /// The write error.
    pub fn append_last(&self, event: LogEvent) -> Result<(), LogError> {
        self.write(&mut self.lock(), event)
    }

    /// Seals one event as the next line and writes it.
    fn write(&self, state: &mut State, event: LogEvent) -> Result<(), LogError> {
        let record = LogRecord {
            time: Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string(),
            sequence: state.sequence,
            session: self.session.clone(),
            user: self.user.clone(),
            host: self.host.clone(),
            event: event.redacted(&|text| self.guard.scrub(text)),
            previous_hash: state.previous_hash.clone(),
        };
        let written = seal(&record).and_then(|(mut line, hash)| {
            line.push('\n');
            state.write(&line).map(|()| hash)
        });
        match written {
            Ok(hash) => {
                state.sequence += 1;
                state.previous_hash = hash;
                Ok(())
            }
            Err(error) => {
                state.failure.get_or_insert_with(|| error.to_string());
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

    /// The state of a log nothing else holds yet.
    fn state_mut(&mut self) -> &mut State {
        self.state
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl State {
    /// Checks the file is still as this log left it, then writes one line.
    fn write(&mut self, line: &str) -> Result<(), LogError> {
        if let Some(expected) = self.expected_len {
            let found = std::fs::metadata(&self.path).map(|meta| meta.len());
            let reason = match found {
                Err(error) => Some(format!("the file is gone ({error})")),
                Ok(len) if len != expected => Some(format!(
                    "it is {len} bytes where this session wrote {expected}: something else changed it"
                )),
                Ok(_) => None,
            };
            if let Some(detail) = reason {
                return Err(LogError::Io {
                    path: self.path.clone(),
                    detail,
                });
            }
        }
        self.writer
            .write_all(line.as_bytes())
            .and_then(|()| self.writer.flush())
            .map_err(|error| LogError::io(self.path.as_path(), &error))?;
        if let Some(expected) = &mut self.expected_len {
            *expected += u64::try_from(line.len()).unwrap_or(u64::MAX);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use anvil_types::redact::{ExtraPattern, Redactor};
    use chrono::TimeZone as _;

    use super::*;
    use crate::log::chain::verify;
    use crate::log::record::EndReason;

    fn start() -> LogEvent {
        LogEvent::SessionStart {
            anvil_version: "1.2.3".to_owned(),
            windows_user: None,
            build_commit: "abc123".to_owned(),
            binary_sha256: "b".repeat(64),
            policy_sha256: "c".repeat(64),
            policy_allows: "Anvil may read files.".to_owned(),
            project_folder: r"C:\src\app".to_owned(),
            windows_version: "Microsoft Windows [Version 10.0.26200.1]".to_owned(),
            model_endpoint: "models.internal.example:443".to_owned(),
            model: "m".to_owned(),
        }
    }

    fn end() -> LogEvent {
        LogEvent::SessionEnd {
            reason: EndReason::UserQuit,
            error: None,
            tasks: 0,
        }
    }

    fn create(path: &Path) -> Result<SessionLog, LogError> {
        SessionLog::create(path, "s1", "dev", "ws-17", DataGuard::default())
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
    fn every_line_names_when_which_session_who_and_where_and_the_file_verifies() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("2026-01-01").join("s.jsonl");
        let log = create(&path).expect("create");
        log.append(start()).expect("append");
        log.append(end()).expect("append");
        let text = std::fs::read_to_string(&path).expect("read");
        assert_eq!(
            text.lines().count(),
            2,
            "one line for each event, as it happens"
        );
        let records = verify(&text).expect("intact");
        for (index, sealed) in records.iter().enumerate() {
            let record = &sealed.record;
            assert_eq!(record.sequence, u64::try_from(index).expect("small") + 1);
            assert_eq!(
                (
                    record.session.as_str(),
                    record.user.as_str(),
                    record.host.as_str()
                ),
                ("s1", "dev", "ws-17")
            );
            let time = DateTime::parse_from_rfc3339(&record.time).expect("a full timestamp");
            assert_eq!(
                record.time.len(),
                "2026-12-01T14:03:22.418-05:00".len(),
                "milliseconds and an offset: {}",
                record.time
            );
            assert_eq!(
                time.offset().local_minus_utc(),
                Local::now().offset().local_minus_utc(),
                "local time with its offset"
            );
        }
        assert!(text.starts_with(r#"{"time":""#) && text.contains(r#","sequence":1,"session":"s1","user":"dev","host":"ws-17","event":"session_start","anvil_version":"1.2.3","#), "{text}");
    }

    #[test]
    fn every_text_passes_the_redactor_before_it_is_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.jsonl");
        let secret = format!("sk-{}", "a1".repeat(14));
        let extra = vec![ExtraPattern {
            kind: "employee-id".to_owned(),
            regex: "E[0-9]{6}".to_owned(),
        }];
        let redactor = Redactor::new(&extra, Vec::new(), &[]).expect("a redactor");
        let guard = DataGuard::new(Arc::new(redactor));
        let log = SessionLog::create(&path, "s1", "E123456", "ws-17", guard).expect("create");
        log.append(start()).expect("append");
        log.append(LogEvent::Refusal {
            refused: format!("a request holding {secret}"),
            reason: format!("asked by E654321 with {secret}"),
        })
        .expect("append");
        let text = std::fs::read_to_string(&path).expect("read");
        verify(&text).expect("the redacted lines are what was sealed");
        assert!(!text.contains(&secret), "{text}");
        assert!(
            !text.contains("E123456") && !text.contains("E654321"),
            "{text}"
        );
        assert!(text.contains("[REDACTED:api_key]") && text.contains("[REDACTED:employee-id]"));
    }

    #[test]
    fn a_log_never_continues_a_file_that_already_exists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, "left by something else\n").expect("write");
        assert!(matches!(create(&path), Err(LogError::Io { .. })));
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "left by something else\n",
            "and it is not touched"
        );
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
        let log = SessionLog::over(
            PathBuf::from("log"),
            Box::new(Broken),
            "s1",
            "dev",
            "ws-17",
            DataGuard::default(),
        );
        assert!(matches!(log.append(start()), Err(LogError::Io { .. })));
        assert!(log.failure().is_some_and(|f| f.contains("disk full")));
        assert!(matches!(log.append(end()), Err(LogError::Stopped { .. })));
    }

    /// A writer that fails its first write and takes every later one.
    struct FailsOnce(bool, Arc<Mutex<Vec<u8>>>);

    impl Write for FailsOnce {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                self.1.lock().expect("lock").extend_from_slice(buf);
                Ok(buf.len())
            } else {
                Err(std::io::Error::other("the share went away"))
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn after_a_failure_only_the_last_line_is_tried_again() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let log = SessionLog::over(
            PathBuf::from("log"),
            Box::new(FailsOnce(false, Arc::clone(&written))),
            "s1",
            "dev",
            "ws-17",
            DataGuard::default(),
        );
        assert!(log.append(start()).is_err());
        assert!(matches!(log.append(start()), Err(LogError::Stopped { .. })));
        assert!(
            written.lock().expect("lock").is_empty(),
            "the log stays stopped"
        );
        log.append_last(end())
            .expect("the writer takes lines again");
        let text = String::from_utf8(written.lock().expect("lock").clone()).expect("utf-8");
        assert!(
            text.contains(r#""sequence":1,"#),
            "it continues the chain: {text}"
        );
        assert!(
            log.failure()
                .is_some_and(|f| f.contains("the share went away")),
            "the first failure is the one that is kept"
        );
    }

    #[test]
    fn a_folder_that_cannot_be_created_fails_the_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").expect("write");
        assert!(matches!(
            create(&blocker.join("day").join("s.jsonl")),
            Err(LogError::Io { .. })
        ));
    }

    /// Changes a log file behind the session; `true` when Windows let it.
    type Tamper = fn(&Path) -> bool;

    /// Every way something else can change a session's log file.
    const TAMPER: [(&str, Tamper); 4] = [
        ("removed", |path| std::fs::remove_file(path).is_ok()),
        ("cut", |path| std::fs::write(path, "").is_ok()),
        ("appended to", |path| {
            std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .and_then(|mut file| file.write_all(b"extra\n"))
                .is_ok()
        }),
        ("replaced", |path| {
            let other = path.with_extension("other");
            std::fs::write(&other, "x").is_ok() && std::fs::rename(&other, path).is_ok()
        }),
    ];

    #[test]
    fn a_removed_replaced_cut_or_appended_log_file_fails_the_next_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Where Windows refuses the change while the session holds the
        // file, that refusal is the protection; otherwise the next write
        // must fail. Either way the tampered file takes no further line.
        for (what, change) in TAMPER {
            let path = dir.path().join(what.replace(' ', "-")).join("s.jsonl");
            let log = create(&path).expect("create");
            log.append(start()).expect("append");
            if change(&path) {
                assert!(log.append(end()).is_err(), "a {what} file is noticed");
                assert!(log.failure().is_some(), "{what}");
                assert!(matches!(log.append(end()), Err(LogError::Stopped { .. })));
            } else {
                log.append(end())
                    .expect("the file is intact, so the log goes on");
            }
        }
    }

    /// The same changes to a file that is open without the sharing mode,
    /// as on a share that does not enforce it: Windows lets them through,
    /// and the log notices each by the length of the file.
    #[test]
    fn a_file_changed_behind_the_log_is_noticed_by_its_length() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (what, change) in TAMPER {
            let path = dir.path().join(format!("{}.jsonl", what.replace(' ', "-")));
            std::fs::write(&path, "").expect("write");
            let writer = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .expect("open");
            let mut log = SessionLog::over(
                path.clone(),
                Box::new(writer),
                "s1",
                "dev",
                "ws-17",
                DataGuard::default(),
            );
            log.state_mut().expected_len = Some(0);
            log.append(start()).expect("append");
            if !change(&path) {
                // An open file cannot be renamed over on every Windows version.
                assert_eq!(what, "replaced", "the file was not {what}");
                continue;
            }
            let error = log.append(end()).expect_err("noticed");
            let text = error.to_string();
            assert!(
                text.contains("something else changed it") || text.contains("the file is gone"),
                "{what}: {text}"
            );
            let left = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(!left.contains("session_end"), "nothing is written after it");
        }
    }
}
