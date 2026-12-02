//! The session log: a hash-chained record of what each session did,
//! written to the folder the policy names. It never leaves the machine;
//! anvil sends no usage data anywhere.
//!
//! The crate consumes values that the CLI derives from loop events and
//! never calls into the agent loop, so it depends on `anvil-types` only.
//! It must never depend on `anvil-core`.

#[cfg(not(windows))]
compile_error!("Anvil supports Windows only.");

pub mod audit;
