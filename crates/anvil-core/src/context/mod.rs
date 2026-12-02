//! Context management: the project's guidance file and the conversation
//! with automatic compaction. Both live in memory; nothing here writes a
//! file.

pub mod conversation;
pub mod instructions;

pub use conversation::{
    Compaction, Conversation, KEEP_LAST_TURNS, collect_text, estimate_tokens, render_transcript,
};
pub use instructions::{ProjectInstruction, project_instruction};
