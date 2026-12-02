//! The session log: one append-only, hash-chained file per session under
//! the policy's `[logs] dir`, written as each thing happens.
//!
//! [`record`] defines a line and the events it can hold, [`chain`] seals
//! and verifies lines, and [`file`] appends them. `docs/LOG_FORMAT.md`
//! describes the format for the people who read the logs;
//! `tests/log_format_doc.rs` holds that document to what this module
//! writes.
//!
//! Anvil only ever adds a line to the log of the running session. It
//! never deletes, rotates or rewrites a log: how long logs are kept is up
//! to whoever owns the folder.

pub mod chain;
pub mod file;
pub mod record;

pub use chain::{GENESIS, LogError, SealedRecord, open_line, seal, verify};
pub use file::{SessionLog, file_name_refusal, session_log_path};
pub use record::{
    CallDecision, CallResult, EndReason, FileChangeKind, LogEvent, LogRecord, PlanAnswer, UNPARSED,
    arguments_as_sent, sha256_hex,
};
