//! The `complete_step` tool: the loop's own tool for marking a plan step done.
//!
//! It exists so a tick is one more call beside a step's last edit. The plan
//! lives in memory, shared with the loop ([`SharedPlan`]); the tool writes
//! nothing to disk and asks nobody. Only [`AgentLoop`](super::AgentLoop)
//! registers it, because only a loop session has a plan.

use std::sync::{Arc, Mutex};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::plan::{Plan, Tick};
use crate::provider::lock_or_recover;
use crate::tools::{Access, Tool, ToolContext, ToolFuture, ToolOutput, parse_args, schema_for};

/// The tool's name.
pub const COMPLETE_STEP: &str = "complete_step";

/// The running task's plan, held in memory by the loop and this tool.
/// `None` until the model has written one.
pub type SharedPlan = Arc<Mutex<Option<Plan>>>;

/// Arguments of the `complete_step` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct CompleteStepArgs {
    /// The number of the finished step, as written in the plan.
    pub step: u32,
}

/// Ticks one step's checkbox in the session's plan.
pub struct CompleteStep {
    /// The plan the loop holds.
    plan: SharedPlan,
}

impl CompleteStep {
    /// The tool over a session's plan.
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan the loop holds.
    ///
    /// # Returns
    ///
    /// The tool.
    pub fn new(plan: SharedPlan) -> Self {
        Self { plan }
    }
}

impl Tool for CompleteStep {
    fn name(&self) -> &str {
        COMPLETE_STEP
    }

    fn description(&self) -> &str {
        "Marks one step of the approved plan as done. Call it in the same turn as the step's \
         last edit, as one more call beside that edit, never in a turn of its own."
    }

    fn schema(&self) -> Value {
        schema_for::<CompleteStepArgs>()
    }

    fn access(&self) -> Access {
        Access::Write
    }

    fn asks(&self) -> bool {
        false
    }

    fn run<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: CompleteStepArgs = match parse_args(args) {
                Ok(args) => args,
                Err(output) => return output,
            };
            let mut plan = lock_or_recover(&self.plan);
            let Some(plan) = plan.as_mut() else {
                return ToolOutput::error("this task has no plan".to_owned());
            };
            let step = args.step;
            match plan.tick(step) {
                Tick::Ticked => ToolOutput::ok(format!("step {step} marked done")),
                Tick::AlreadyDone => ToolOutput::ok(format!("step {step} was already done")),
                Tick::NoSuchStep => ToolOutput::error(format!("the plan has no step {step}")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A plan with these steps and no files or commands.
    const SECTIONS: &str = "## Files\nNone\n## Commands\nNone\n";

    fn tool(steps: Option<&str>) -> (CompleteStep, SharedPlan) {
        let plan = steps.map(|steps| {
            Plan::parse(&format!("# Plan\n\n{steps}{SECTIONS}"))
                .expect("shape")
                .expect("a plan")
        });
        let shared: SharedPlan = Arc::new(Mutex::new(plan));
        (CompleteStep::new(Arc::clone(&shared)), shared)
    }

    fn done(plan: &SharedPlan) -> Vec<bool> {
        lock_or_recover(plan)
            .as_ref()
            .expect("a plan")
            .steps
            .iter()
            .map(|step| step.done)
            .collect()
    }

    #[test]
    fn schema_snapshot() {
        insta::assert_json_snapshot!(tool(None).0.schema());
    }

    #[tokio::test]
    async fn ticks_the_step_in_memory_and_writes_no_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path());
        let (tool, plan) = tool(Some("1. [ ] First\n2. [ ] Second\n"));

        let output = tool.run(json!({"step": 2}), &ctx).await;
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(output.content, "step 2 marked done");
        assert_eq!(done(&plan), [false, true]);

        let again = tool.run(json!({"step": 2}), &ctx).await;
        assert!(!again.is_error);
        assert_eq!(again.content, "step 2 was already done");
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("read").count(),
            0,
            "the plan is not a file"
        );
        assert!(!tool.asks(), "a tick asks nobody");
    }

    #[tokio::test]
    async fn a_missing_step_or_plan_is_an_error() {
        let ctx = ToolContext::new(".");
        let (no_plan, _) = tool(None);
        let output = no_plan.run(json!({"step": 1}), &ctx).await;
        assert!(output.is_error);
        assert_eq!(output.content, "this task has no plan");

        let (with_plan, _) = tool(Some("1. [ ] First\n"));
        let no_step = with_plan.run(json!({"step": 7}), &ctx).await;
        assert!(no_step.is_error);
        assert_eq!(no_step.content, "the plan has no step 7");

        let bad_args = with_plan.run(json!({"step": "one"}), &ctx).await;
        assert!(bad_args.is_error);
    }
}
