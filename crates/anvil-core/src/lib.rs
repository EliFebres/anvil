//! Agent loop, tool registry, the model provider, context management and
//! the session log for anvil.
//!
//! Depends on anvil-types only. Never depends on the CLI, which wires a
//! session together from the outside.

#[cfg(not(windows))]
compile_error!("Anvil supports Windows only.");

pub mod agent;
pub mod context;
pub mod git;
pub mod guard;
pub mod job;
pub mod log;
pub mod net;
pub mod outline;
pub mod provider;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod tools;
