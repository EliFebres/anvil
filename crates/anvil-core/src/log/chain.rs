//! The hash chain: one record per line, each sealed with its own SHA-256
//! and carrying the SHA-256 of the line before it.
//!
//! # Canonical form
//!
//! A record's canonical bytes are the compact JSON (UTF-8, no spaces, no
//! escaping beyond what JSON requires) of [`LogRecord`] with its keys in
//! the order they are declared: `time`, `sequence`, `session`, `user`,
//! `host`, `event`, the event's own fields, `previous_hash`. A map's keys
//! are sorted. No field holds a floating-point number. The stored line is
//! the canonical bytes with `,"hash":"<64 hex>"` put before the closing
//! `}`, where the hash is the SHA-256 of the canonical bytes.
//! `previous_hash` of the first line is [`GENESIS`], 64 zeros, and
//! `sequence` counts from 1.
//!
//! [`verify`] reads the file as UTF-8 with LF line ends; every line, the
//! last included, ends with a newline. For each line it cuts at the last
//! `,"hash":"`, adds `}` to the part before, compares its SHA-256 with the
//! 64 lowercase digits after, parses it (a duplicate key is an error),
//! serializes the parsed record again and requires the same bytes, so an
//! extra, missing or reordered field, an escape JSON does not require, or
//! a space is a break even when the line was resealed. Then `sequence`
//! must count up by one from 1, `previous_hash` must be the hash of the
//! line before, every record must name the first one's session, the
//! first record must be `session_start` and no later one may be, and no
//! line may follow `session_end`.
//!
//! The chain shows a line edited, removed or moved inside the file, and
//! lines added after the end of a session. It cannot show that lines were
//! cut from the end at a line boundary, or that the whole file was
//! rewritten by someone who can write it and recompute every hash; a log
//! folder where users can add files but not change them covers that.

use std::path::PathBuf;

use thiserror::Error;

use super::record::{LogEvent, LogRecord, sha256_hex};

/// `previous_hash` of the first line of a session.
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// What separates a record's canonical bytes from its own hash.
const HASH_KEY: &str = ",\"hash\":\"";

/// Why a log could not be written, read or trusted.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LogError {
    /// A file or folder could not be read or written.
    #[error("cannot write or read the session log {}: {detail}", path.display())]
    Io {
        /// The path that failed.
        path: PathBuf,
        /// The operating system's message.
        detail: String,
    },
    /// A record could not be serialized.
    #[error("cannot serialize a log record: {detail}")]
    Serialize {
        /// The serializer's message.
        detail: String,
    },
    /// The chain breaks at a line.
    #[error("line {line}: {reason}")]
    Broken {
        /// The line, starting at 1.
        line: usize,
        /// What is wrong with it.
        reason: String,
    },
    /// An earlier write failed, so nothing more is written.
    #[error("the session log stopped after a failed write: {detail}")]
    Stopped {
        /// The first failure.
        detail: String,
    },
}

impl LogError {
    /// Wraps an I/O error with the path it concerned.
    ///
    /// # Arguments
    ///
    /// * `path` - The path that failed.
    /// * `error` - The error.
    ///
    /// # Returns
    ///
    /// The wrapped error.
    pub fn io(path: impl Into<PathBuf>, error: &std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            detail: error.to_string(),
        }
    }
}

/// One record read back from a file, with its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedRecord {
    /// The record.
    pub record: LogRecord,
    /// Its own hash.
    pub hash: String,
}

/// Seals a record into the line that is stored.
///
/// # Arguments
///
/// * `record` - The record.
///
/// # Returns
///
/// The line without a newline, and the record's hash.
///
/// # Errors
///
/// [`LogError::Serialize`] when the record cannot be serialized.
pub fn seal(record: &LogRecord) -> Result<(String, String), LogError> {
    let canonical = serde_json::to_string(record).map_err(|error| LogError::Serialize {
        detail: error.to_string(),
    })?;
    debug_assert!(
        canonical.ends_with('}'),
        "a record serializes as a JSON object"
    );
    let hash = sha256_hex(canonical.as_bytes());
    let open = &canonical[..canonical.len() - 1];
    Ok((format!("{open}{HASH_KEY}{hash}\"}}"), hash))
}

/// Opens one stored line: checks its hash and parses it.
///
/// # Arguments
///
/// * `line` - The line, without its newline.
///
/// # Returns
///
/// The record.
///
/// # Errors
///
/// A reason in plain words when the line has no hash, the hash does not
/// match the content, the content is not a record, or it is not written
/// in the canonical form.
pub fn open_line(line: &str) -> Result<SealedRecord, String> {
    let cut = line
        .rfind(HASH_KEY)
        .ok_or_else(|| "the line is not a log record: it has no hash at its end".to_owned())?;
    let rest = &line[cut + HASH_KEY.len()..];
    let hash = rest
        .strip_suffix("\"}")
        .filter(|hash| {
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or_else(|| {
            "the hash at the end of the line is not 64 lowercase hex digits".to_owned()
        })?;
    let canonical = format!("{}}}", &line[..cut]);
    if sha256_hex(canonical.as_bytes()) != hash {
        return Err(
            "the hash does not match the content of the line: the line was edited".to_owned(),
        );
    }
    let record: LogRecord = serde_json::from_str(&canonical)
        .map_err(|error| format!("the line is not a log record: {error}"))?;
    // Byte equality with the re-serialization, so one record has exactly one
    // valid line and two verifiers cannot read the same line differently.
    let again = serde_json::to_string(&record)
        .map_err(|error| format!("the record does not serialize: {error}"))?;
    if again != canonical {
        return Err(
            "the line is not written the way Anvil writes it (an extra, missing or reordered key, an escape or a space)"
                .to_owned(),
        );
    }
    Ok(SealedRecord {
        record,
        hash: hash.to_owned(),
    })
}

/// Checks a whole session log and stops at the first break.
///
/// Every line must end with a newline; a blank line is a break.
///
/// # Arguments
///
/// * `text` - The file's contents.
///
/// # Returns
///
/// The records, in order. Never empty.
///
/// # Errors
///
/// [`LogError::Broken`] naming the first line that does not follow, with
/// the reason in plain words: an edited line (its hash does not match), a
/// removed or moved line (its `sequence` or `previous_hash` does not
/// follow from the line before), a line of another session, a last line
/// without a newline, a file without lines, a first line that is not
/// `session_start`, a second `session_start`, or a line after
/// `session_end`.
pub fn verify(text: &str) -> Result<Vec<SealedRecord>, LogError> {
    let mut records: Vec<SealedRecord> = Vec::new();
    let mut lines: Vec<&str> = text.split('\n').collect();
    let complete = lines.pop().is_some_and(str::is_empty);
    for (index, line) in lines.iter().enumerate() {
        let broken = |reason: String| LogError::Broken {
            line: index + 1,
            reason,
        };
        let sealed = open_line(line).map_err(broken)?;
        let expected_sequence = u64::try_from(records.len()).unwrap_or(u64::MAX) + 1;
        let expected_previous = records.last().map_or(GENESIS, |last| last.hash.as_str());
        match records.first() {
            None if !matches!(sealed.record.event, LogEvent::SessionStart { .. }) => {
                return Err(broken(format!(
                    "the first line is {}, not session_start: the start of the log was removed or replaced",
                    sealed.record.event.name()
                )));
            }
            Some(first) if first.record.session != sealed.record.session => {
                return Err(broken(format!(
                    "the line belongs to session {}, not {}",
                    sealed.record.session, first.record.session
                )));
            }
            _ => {}
        }
        if sealed.record.sequence != expected_sequence {
            return Err(broken(format!(
                "sequence is {} where {expected_sequence} was expected: a line was removed or moved",
                sealed.record.sequence
            )));
        }
        if sealed.record.previous_hash != expected_previous {
            return Err(broken(
                "previous_hash is not the hash of the line before: a line was removed, moved or replaced"
                    .to_owned(),
            ));
        }
        // These hold for a chain whose hashes all follow, so they catch
        // lines added by someone who recomputed the hashes.
        let ended = records
            .last()
            .is_some_and(|last| matches!(last.record.event, LogEvent::SessionEnd { .. }));
        if ended {
            return Err(broken(format!(
                "the line comes after session_end, the last line of a log: {} was added to a finished log",
                sealed.record.event.name()
            )));
        }
        if !records.is_empty() && matches!(sealed.record.event, LogEvent::SessionStart { .. }) {
            return Err(broken(
                "a second session_start: a log holds one session, which starts once".to_owned(),
            ));
        }
        records.push(sealed);
    }
    if !complete {
        return Err(LogError::Broken {
            line: lines.len() + 1,
            reason: "the last line has no newline: the file was cut or appended to by hand"
                .to_owned(),
        });
    }
    if records.is_empty() {
        return Err(LogError::Broken {
            line: 1,
            reason: "the file holds no lines, and every log starts with session_start".to_owned(),
        });
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::record::EndReason;

    /// A session of `count` lines: its start, then one refusal per line.
    fn records(count: u64) -> Vec<LogRecord> {
        (1..=count)
            .map(|sequence| LogRecord {
                time: "2026-12-01T14:03:22.418-05:00".to_owned(),
                sequence,
                session: "s1".to_owned(),
                user: "u".to_owned(),
                host: "h".to_owned(),
                event: if sequence == 1 {
                    start()
                } else {
                    LogEvent::Refusal {
                        refused: format!("thing {sequence}"),
                        reason: "a rule".to_owned(),
                    }
                },
                previous_hash: String::new(),
            })
            .collect()
    }

    fn start() -> LogEvent {
        LogEvent::SessionStart {
            anvil_version: "0.0.0".to_owned(),
            windows_user: None,
            build_commit: "unknown".to_owned(),
            binary_sha256: "unknown".to_owned(),
            policy_sha256: "0".repeat(64),
            policy_allows: "Anvil may read files.".to_owned(),
            project_folder: r"C:\src\app".to_owned(),
            windows_version: "unknown".to_owned(),
            model_endpoint: "models.internal.example:443".to_owned(),
            model: "m".to_owned(),
        }
    }

    /// Seals records into a chain, each after the one before.
    fn chain_of(records: Vec<LogRecord>) -> Vec<String> {
        let mut previous = GENESIS.to_owned();
        records
            .into_iter()
            .map(|mut record| {
                record.previous_hash = previous.clone();
                let (line, hash) = seal(&record).expect("seal");
                previous = hash;
                line
            })
            .collect()
    }

    /// A valid log of `count` lines.
    fn chain(count: u64) -> Vec<String> {
        chain_of(records(count))
    }

    fn file(lines: &[String]) -> String {
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

    /// The line and reason of the break in `lines`.
    fn break_in(lines: &[String]) -> (usize, String) {
        match verify(&file(lines)) {
            Err(LogError::Broken { line, reason }) => (line, reason),
            other => panic!("expected a break: {other:?}"),
        }
    }

    #[test]
    fn a_sealed_line_is_the_canonical_json_with_its_hash_last() {
        let record = &records(2)[1];
        let (line, hash) = seal(record).expect("seal");
        let canonical = serde_json::to_string(record).expect("json");
        assert_eq!(hash, sha256_hex(canonical.as_bytes()));
        assert_eq!(
            line,
            format!(
                r#"{{"time":"2026-12-01T14:03:22.418-05:00","sequence":2,"session":"s1","user":"u","host":"h","event":"refusal","refused":"thing 2","reason":"a rule","previous_hash":"","hash":"{hash}"}}"#
            ),
            "the keys every line carries, in their order, around the event's own"
        );
    }

    #[test]
    fn an_intact_log_verifies_and_gives_its_records() {
        let verified = verify(&file(&chain(4))).expect("intact");
        assert_eq!(verified.len(), 4);
        assert_eq!(verified[0].record.sequence, 1);
        assert_eq!(verified[0].record.previous_hash, GENESIS);
        assert_eq!(verified[3].record.previous_hash, verified[2].hash);
    }

    #[test]
    fn the_chain_detects_an_edit_a_removal_and_a_reorder_at_the_right_line() {
        let lines = chain(5);

        let mut edited = lines.clone();
        edited[2] = edited[2].replace("thing 3", "thing 9");
        let (line, reason) = break_in(&edited);
        assert_eq!(line, 3, "{reason}");
        assert!(reason.contains("was edited"), "{reason}");

        let mut removed = lines.clone();
        removed.remove(2);
        let (line, reason) = break_in(&removed);
        assert_eq!(line, 3, "the line after the gap: {reason}");
        assert!(reason.contains("removed or moved"), "{reason}");

        let mut reordered = lines.clone();
        reordered.swap(1, 2);
        let (line, reason) = break_in(&reordered);
        assert_eq!(line, 2, "the first line out of place: {reason}");
        assert!(reason.contains("removed or moved"), "{reason}");

        let mut headless = lines.clone();
        headless.remove(0);
        let (line, reason) = break_in(&headless);
        assert_eq!(line, 1, "{reason}");
        assert!(reason.contains("session_start"), "{reason}");
    }

    #[test]
    fn a_line_resealed_after_an_edit_still_breaks_the_next_link() {
        let lines = chain(3);
        let mut changed = records(3).remove(1);
        changed.previous_hash = open_line(&lines[0]).expect("open").hash;
        changed.event = LogEvent::SessionEnd {
            reason: EndReason::UserQuit,
            error: None,
            tasks: 0,
        };
        let (line, _) = seal(&changed).expect("seal");
        let (at, reason) = break_in(&[lines[0].clone(), line, lines[2].clone()]);
        assert_eq!(at, 3, "{reason}");
        assert!(reason.contains("previous_hash"), "{reason}");
    }

    #[test]
    fn blank_lines_cut_lines_and_lines_of_another_session_are_breaks() {
        let lines = chain(2);
        let with_blank = format!("{}\n\n{}\n", lines[0], lines[1]);
        assert!(matches!(
            verify(&with_blank),
            Err(LogError::Broken { line: 2, .. })
        ));
        let cut = format!("{}\n{}", lines[0], lines[1]);
        assert!(matches!(
            verify(&cut),
            Err(LogError::Broken { line: 2, ref reason }) if reason.contains("no newline")
        ));
        let mut other = records(2);
        other[1].session = "s2".to_owned();
        let (at, reason) = break_in(&chain_of(other));
        assert_eq!(at, 2);
        assert!(reason.contains("session s2"), "{reason}");
    }

    #[test]
    fn a_log_must_hold_lines_and_start_with_session_start() {
        assert!(matches!(
            verify(""),
            Err(LogError::Broken { line: 1, ref reason }) if reason.contains("no lines")
        ));
        let mut headless = records(3);
        headless.remove(0);
        for (index, record) in headless.iter_mut().enumerate() {
            record.sequence = u64::try_from(index).expect("small") + 1;
        }
        let (line, reason) = break_in(&chain_of(headless));
        assert_eq!(line, 1);
        assert!(reason.contains("not session_start"), "{reason}");
    }

    /// Reseals `line` after `edit` changed its canonical bytes.
    fn resealed(line: &str, edit: impl Fn(&str) -> String) -> String {
        let cut = line.rfind(HASH_KEY).expect("hash");
        let body = edit(&format!("{}}}", &line[..cut]));
        let hash = sha256_hex(body.as_bytes());
        format!("{}{HASH_KEY}{hash}\"}}", &body[..body.len() - 1])
    }

    #[test]
    fn a_line_that_is_not_the_canonical_form_is_a_break_even_when_resealed() {
        let lines = chain(1);
        let cases: Vec<(&str, String)> = vec![
            (
                "extra key",
                resealed(&lines[0], |b| {
                    b.replacen(r#""host":"h""#, r#""host":"h","extra":"x""#, 1)
                }),
            ),
            (
                "escape",
                resealed(&lines[0], |b| {
                    b.replacen(
                        r#""model":"m""#,
                        &format!("\"model\":\"{}u006d\"", char::from(92u8)),
                        1,
                    )
                }),
            ),
            (
                "duplicate key",
                resealed(&lines[0], |b| {
                    b.replacen(r#""host":"h""#, r#""host":"h","host":"evil""#, 1)
                }),
            ),
            (
                "duplicate key of the event",
                resealed(&lines[0], |b| {
                    b.replacen(r#""model":"m""#, r#""model":"evil","model":"m""#, 1)
                }),
            ),
            (
                "key order",
                resealed(&lines[0], |b| {
                    b.replacen(r#""user":"u","host":"h""#, r#""host":"h","user":"u""#, 1)
                }),
            ),
            (
                "key order inside the event",
                resealed(&lines[0], |b| {
                    b.replacen(
                        r#""windows_version":"unknown","model_endpoint":"models.internal.example:443""#,
                        r#""model_endpoint":"models.internal.example:443","windows_version":"unknown""#,
                        1,
                    )
                }),
            ),
            (
                "space",
                resealed(&lines[0], |b| {
                    b.replacen(r#""sequence":1"#, r#""sequence": 1"#, 1)
                }),
            ),
            (
                "unknown event",
                resealed(&lines[0], |b| {
                    b.replacen(
                        r#""event":"session_start""#,
                        r#""event":"session_begin""#,
                        1,
                    )
                }),
            ),
            (
                "explicit null for a key that is left out",
                resealed(
                    &seal(&LogRecord {
                        event: LogEvent::SessionEnd {
                            reason: EndReason::UserQuit,
                            error: None,
                            tasks: 0,
                        },
                        previous_hash: GENESIS.to_owned(),
                        ..records(1).remove(0)
                    })
                    .expect("seal")
                    .0,
                    |b| {
                        b.replacen(
                            r#""reason":"user_quit""#,
                            r#""reason":"user_quit","error":null"#,
                            1,
                        )
                    },
                ),
            ),
        ];
        for (what, line) in cases {
            assert_ne!(line, lines[0], "{what} changed the line");
            let opened = open_line(&line);
            assert!(opened.is_err(), "{what}: {opened:?}");
        }
        let upper = lines[0].replace(
            &open_line(&lines[0]).expect("open").hash,
            &open_line(&lines[0]).expect("open").hash.to_uppercase(),
        );
        if upper != lines[0] {
            assert!(open_line(&upper).is_err(), "an upper case hash");
        }
    }

    #[test]
    fn nothing_follows_session_end_and_a_session_starts_once() {
        let end = || LogEvent::SessionEnd {
            reason: EndReason::UserQuit,
            error: None,
            tasks: 1,
        };
        // A whole log, then lines appended with their hashes recomputed.
        let mut appended = records(5);
        appended[2].event = end();
        let (line, reason) = break_in(&chain_of(appended));
        assert_eq!(line, 4, "{reason}");
        assert!(reason.contains("after session_end"), "{reason}");

        let mut restarted = records(4);
        restarted[2].event = end();
        restarted[3].event = start();
        let (line, reason) = break_in(&chain_of(restarted));
        assert_eq!(line, 4, "{reason}");
        assert!(reason.contains("after session_end"), "{reason}");

        // A second start in a log that never ended.
        let mut twice = records(3);
        twice[2].event = start();
        let (line, reason) = break_in(&chain_of(twice));
        assert_eq!(line, 3, "{reason}");
        assert!(reason.contains("second session_start"), "{reason}");

        // The end as the last line is a whole log.
        let mut whole = records(3);
        whole[2].event = end();
        assert_eq!(verify(&file(&chain_of(whole))).expect("intact").len(), 3);
    }
}
