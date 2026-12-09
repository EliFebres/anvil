//! Shared types for anvil.
//!
//! This crate holds the policy file ([`policy`]): its schema, its
//! validation and its loader, with the ownership check that runs before
//! it is read. [`shell`] holds the conservative command parser the
//! policy's allowlist validates commands with. [`redact`] holds the secret
//! shapes and the redactor every tool result passes through. [`child_env`]
//! is the one list of environment variables a child process receives, and
//! [`private_fs`] the one place anvil creates its own files. The crate
//! depends on no other workspace crate, and never on tokio or reqwest.

#[cfg(not(windows))]
compile_error!("Anvil supports Windows only.");

pub mod child_env;
pub mod deny;
pub mod flags;
pub mod policy;
pub mod private_fs;
pub mod process_env;
pub mod redact;
pub mod shell;
