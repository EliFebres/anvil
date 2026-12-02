//! Cross-project memory and coding-style rules.
//!
//! Two hand-editable stores under `~/.anvil/`:
//!
//! - `rules.toml`: standing coding rules ([`RuleSet`]). They go into the
//!   system prompt of a project in a matching language.
//! - `memory/`: one Markdown file per topic, one fact per line
//!   ([`FactStore`]). [`load_memory`] renders them for the prompt under a
//!   token cap, and [`facts::extract`] turns a session transcript into
//!   proposals the user keeps or drops.
//!
//! Beside them lives [`languages`]: language tags by extension and a
//! bounded project scan, so a prompt carries only the rules for the
//! project's languages.
//!
//! Everything here is plain TOML or Markdown: no database, no embeddings,
//! no background process. The crate may depend on anvil-types only and in
//! fact needs nothing from it; never on anvil-core or anvil-compat. The CLI
//! wires it into anvil-core from the outside.

#[cfg(not(windows))]
compile_error!("Anvil supports Windows only.");

pub mod error;
pub mod facts;
pub mod languages;
pub mod paths;
pub mod rules;

pub use error::MemoryError;
pub use facts::extract::{Decision, Proposal};
pub use facts::load::{LoadedMemory, MEMORY_TOKEN_CAP, load_memory};
pub use facts::{FactStore, Topic};
pub use rules::{Rule, RuleSet};
