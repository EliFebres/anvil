//! The session log: one append-only, hash-chained file per session under
//! the policy's `[logs] dir`.
//!
//! [`chain`] defines the record, its canonical form and [`chain::verify`];
//! [`log`] appends records.

pub mod chain;
pub mod event;
pub mod log;

pub use chain::{
    AuditError, GENESIS, Identity, RecordBody, SealedRecord, Verified, verify, verify_log,
};
pub use event::{AuditEvent, Content, ProviderEntry, sha256_hex};
pub use log::{AuditLog, Sink, session_log_path};
