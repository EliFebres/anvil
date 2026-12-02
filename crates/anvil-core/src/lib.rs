//! Agent loop, tool registry, the model provider and context management
//! for anvil.
//!
//! Depends on anvil-types only. Never depends on anvil-audit or the CLI;
//! the CLI wires those in from the outside.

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
