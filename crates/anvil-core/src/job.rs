//! The Windows Job Object that ends every program Anvil started when
//! Anvil itself ends.
//!
//! Security rule: no program outlives the session that started it. At
//! startup Anvil creates a job whose processes Windows ends when the
//! job's last handle closes, and puts its own process into it. Every
//! program Anvil starts from then on is born inside the job, and so is
//! everything that program starts: there is no moment in which a child
//! runs outside it. Anvil holds the only handle and never closes it, so
//! Windows closes it when Anvil exits, crashes or is ended from outside,
//! and the whole tree goes with it. A child cannot leave the job, because
//! the job does not permit breaking away.
//!
//! The job limits how long a program lives, not what it does while it
//! runs. A command that reaches its time limit or is cancelled is ended
//! at once by `tools/shell.rs`, without waiting for Anvil to exit.

use std::sync::OnceLock;

use thiserror::Error;
use win32job::{ExtendedLimitInfo, Job};

/// Why Anvil could not put itself into its job.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "Anvil does not start: Windows did not create the job object that ends started programs together with Anvil ({detail}). Run Anvil from an ordinary console session; if this persists, show this message to an administrator"
)]
pub struct JobError {
    /// What Windows reported.
    pub detail: String,
}

/// The outcome of the one attempt this process makes.
static ENTERED: OnceLock<Result<(), JobError>> = OnceLock::new();

/// Puts this process into a job that Windows ends when Anvil ends, so
/// every program started afterwards ends with it. Calling it again does
/// nothing and returns the first result.
///
/// # Errors
///
/// [`JobError`] when Windows refuses the job; Anvil then starts nothing.
pub fn end_children_with_anvil() -> Result<(), JobError> {
    ENTERED
        .get_or_init(|| {
            enter().map_err(|error| {
                let step = error.to_string();
                JobError {
                    detail: format!("{step}: {}", std::io::Error::from(error)),
                }
            })
        })
        .clone()
}

/// Creates the job and joins it.
fn enter() -> Result<(), win32job::JobError> {
    let mut limits = ExtendedLimitInfo::new();
    limits.limit_kill_on_job_close();
    let job = Job::create_with_limit_info(&limits)?;
    job.assign_current_process()?;
    // The handle stays open for the life of the process: closing it ends
    // every process in the job, this one included.
    let _handle = job.into_handle();
    Ok(())
}
