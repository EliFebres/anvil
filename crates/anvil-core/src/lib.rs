//! Agent loop, tool registry, provider adapters and context management for anvil.
//!
//! Depends on anvil-types only. Never depends on anvil-compat, anvil-memory,
//! anvil-audit or the CLI; those plug in from the outside through the
//! CLI.

#[cfg(not(windows))]
compile_error!("Anvil supports Windows only.");

pub mod agent;
pub mod context;
pub mod git;
pub mod guard;
pub mod net;
pub mod outline;
pub mod provider;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod tools;
