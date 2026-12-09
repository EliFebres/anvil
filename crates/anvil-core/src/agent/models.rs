//! The models of a session: one that writes plans and one that builds
//! them.
//!
//! Security rule: which model runs changes nothing about what it may do.
//! The tools of a step come from `ToolRegistry::phase` alone, which never
//! sees a model, so the planner has the read tools while it plans whoever
//! it is, and no model has a write tool before a person approved a plan.

use std::sync::Arc;

use anvil_types::policy::Role;

use crate::provider::Provider;

/// One model the loop can ask.
#[derive(Clone)]
pub struct LoopModel {
    /// Where its requests go.
    pub provider: Arc<dyn Provider>,
    /// The model or deployment name, as the policy gives it.
    pub name: String,
    /// What the policy configured it as.
    pub role: Role,
    /// Its context window in tokens; compaction runs at 80% of it.
    pub context_window: u32,
}

impl std::fmt::Debug for LoopModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopModel")
            .field("name", &self.name)
            .field("role", &self.role)
            .field("context_window", &self.context_window)
            .finish_non_exhaustive()
    }
}

/// The two models of a session.
#[derive(Debug, Clone)]
pub struct Models {
    /// Writes the plan, with the read tools only.
    pub planner: LoopModel,
    /// Builds the approved plan.
    pub executor: LoopModel,
    /// Whether the two are one model, so there is no other model a stuck
    /// step could be handed to.
    pub one_model: bool,
}

impl Models {
    /// One model for both steps, as when the policy configures only one.
    ///
    /// # Arguments
    ///
    /// * `provider` - Where its requests go.
    /// * `name` - The model name.
    /// * `context_window` - Its context window in tokens.
    ///
    /// # Returns
    ///
    /// The pair, with the same model in both places.
    pub fn one(provider: Arc<dyn Provider>, name: &str, context_window: u32) -> Self {
        let model = |role| LoopModel {
            provider: Arc::clone(&provider),
            name: name.to_owned(),
            role,
            context_window,
        };
        Self {
            planner: model(Role::Planner),
            executor: model(Role::Executor),
            one_model: true,
        }
    }
}
