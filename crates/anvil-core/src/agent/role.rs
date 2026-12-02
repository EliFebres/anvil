//! The jobs a model does in a run, for attributing spend to a provider.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The job a completion was made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Writes the plan.
    Planner,
    /// Builds, and plans when there is no planner.
    Coder,
    /// Writes compaction summaries.
    Summarizer,
    /// Runs delegated subagents.
    Worker,
}

impl Role {
    /// The lowercase name used in summaries and logs.
    ///
    /// # Returns
    ///
    /// The name.
    pub fn name(self) -> &'static str {
        match self {
            Role::Planner => "planner",
            Role::Coder => "coder",
            Role::Summarizer => "summarizer",
            Role::Worker => "worker",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_serialize_lowercase_and_order_by_job() {
        assert_eq!(
            serde_json::to_string(&Role::Planner).expect("json"),
            "\"planner\""
        );
        assert_eq!(Role::Summarizer.to_string(), "summarizer");
        assert_eq!(Role::Worker.to_string(), "worker");
        assert!(Role::Summarizer < Role::Worker);
        assert!(Role::Planner < Role::Coder && Role::Coder < Role::Summarizer);
    }
}
