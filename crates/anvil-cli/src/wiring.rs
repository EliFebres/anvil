//! Everything a session is built from, derived from the policy and the
//! project root and nothing else.
//!
//! [`Wiring::new`] is the one place the policy turns into behaviour: the
//! models of the session and the addresses requests may go to, the redactor, the paths the file tools
//! refuse or never write, the commands the `shell` tool may start, when a
//! person is asked, how the model writes its tool calls, and the token
//! budget. No file in the project and no environment variable other
//! than the one the policy names for the API key changes any of it.

use std::path::PathBuf;
use std::sync::Arc;

use anvil_core::agent::{Limits, LoopConfig, LoopModel, Models};
use anvil_core::guard::DataGuard;
use anvil_core::provider::{
    self, CompletionRequest, Egress, EventStream, Provider, ProviderError, SharedBudget,
    TokenBudget, TokenSource,
};
use anvil_core::tools::workspace::deny_globs;
use anvil_core::tools::{
    CallGate, ChangeJournal, PermissionPrompt, ShellAllowlist, ShellTool, ToolContext,
    ToolRegistry, Workspace,
};
use anvil_types::policy::{Auth, LoadedPolicy, ModelTarget, Targets};
use anvil_types::redact::Redactor;
use anvil_types::shell::ShellMode;
use anyhow::Context as _;

/// What a session is built from.
pub struct Wiring {
    /// The policy in force.
    pub policy: Arc<LoadedPolicy>,
    /// The project root: the folder `anvil run` was started in.
    pub cwd: PathBuf,
    /// The models of the session, resolved from the policy's `[model]`
    /// table.
    pub targets: Targets,
    /// The addresses requests may go to, and how connections are made.
    pub egress: Egress,
    /// Redaction and the untrusted-data delimiters of this session.
    pub guard: DataGuard,
    /// Paths the file tools refuse and paths they never write.
    workspace: Workspace,
    /// The commands the `shell` tool may start; `None` when the policy's
    /// `[shell] mode` is `off`, and then there is no `shell` tool.
    shell: Option<ShellAllowlist>,
    /// The session's token budget, from `[limits] session_tokens`.
    budget: SharedBudget,
}

impl Wiring {
    /// Builds the wiring of a session from the policy.
    ///
    /// # Arguments
    ///
    /// * `policy` - The policy, already loaded and checked.
    /// * `cwd` - The project root.
    ///
    /// # Returns
    ///
    /// The wiring.
    ///
    /// # Errors
    ///
    /// When a policy value cannot be used: an endpoint the egress rules
    /// refuse, a `[files] deny` glob or a `[shell] allow` pattern that
    /// does not compile, or a `[redaction]` pattern that is not usable.
    /// Each message names the policy key.
    pub fn new(policy: Arc<LoadedPolicy>, cwd: PathBuf) -> anyhow::Result<Self> {
        let rules = &policy.policy;
        let targets = rules
            .model
            .targets()
            .map_err(|reason| anyhow::anyhow!("the policy's [model] table: {reason}"))?;
        let egress = Egress::from_model(&rules.model).context("the policy's [model] table")?;
        // The key variable's value is redacted even when its name does
        // not look like a secret.
        let secret_names: Vec<String> = rules.model.api_key_env.iter().cloned().collect();
        let env = anvil_types::process_env::all();
        let redactor = Redactor::new(&rules.redaction.extra_patterns(), env, &secret_names)
            .context("the policy's [redaction] patterns")?;
        let workspace = Workspace {
            denied: deny_globs(&rules.files.deny)
                .map_err(|reason| anyhow::anyhow!("the policy's [files] deny: {reason}"))?,
            protected: vec![policy.path.clone(), rules.logs.dir.clone()],
            session_log: None,
        };
        let shell = match rules.shell.mode {
            ShellMode::Off => None,
            ShellMode::Allowlist => Some(
                ShellAllowlist::new(&rules.shell.allow)
                    .context("the policy's [shell] allow")?
                    .with_rules(&rules.shell.rules),
            ),
        };
        let budget = TokenBudget::shared(rules.limits.session_tokens);
        Ok(Self {
            guard: DataGuard::new(Arc::new(redactor)),
            policy,
            cwd,
            targets,
            egress,
            workspace,
            shell,
            budget,
        })
    }

    /// Replaces the policy's commands with the list tests use, which runs
    /// `cmd` and which no policy can hold; see
    /// [`anvil_core::test_support::cmd_allowlist`].
    #[cfg(test)]
    pub(crate) fn with_test_commands(mut self) -> Self {
        self.shell = Some(anvil_core::test_support::cmd_allowlist());
        self
    }

    /// Signs in when the policy says `auth = "entra"`: finds the Azure
    /// CLI and asks it for the first access token, so a user who has not
    /// run `az login` is told before the first request, not in the middle
    /// of a task.
    ///
    /// # Returns
    ///
    /// The session's token source, or `None` for a policy that does not
    /// use Entra sign-in.
    ///
    /// # Errors
    ///
    /// When the Azure CLI is not found, lies inside the project, or gives
    /// no token. The message says what to do.
    pub async fn sign_in(&self) -> anyhow::Result<Option<Arc<TokenSource>>> {
        let model = &self.policy.policy.model;
        if model.auth != Some(Auth::Entra) {
            return Ok(None);
        }
        // A clone shares what the redactor learns, so the tokens are
        // redacted by the guard and the log as well.
        let redactor = self.guard.redactor();
        let source = TokenSource::locate(model, &self.cwd, redactor)?;
        source.token().await?;
        Ok(Some(Arc::new(source)))
    }

    /// One of the policy's models, behind the one HTTP client.
    ///
    /// # Arguments
    ///
    /// * `target` - The model, one of [`Wiring::targets`].
    /// * `sign_in` - What [`Wiring::sign_in`] returned.
    ///
    /// # Returns
    ///
    /// The provider, drawing on the session's token budget.
    ///
    /// # Errors
    ///
    /// When the policy names a key variable that is not set, or the HTTP
    /// client cannot be built (such as an unreadable `[model] ca_bundle`).
    pub fn provider(
        &self,
        target: &ModelTarget,
        sign_in: Option<&Arc<TokenSource>>,
    ) -> anyhow::Result<Arc<dyn Provider>> {
        let model = &self.policy.policy.model;
        let budget = Arc::clone(&self.budget);
        let provider = provider::from_policy(model, target, sign_in, budget, &self.egress)
            .map_err(|error| match error {
                ProviderError::MissingApiKey { env } => anyhow::anyhow!(
                    "the policy's [model] api_key_env names {env}, which is not set in the environment; set it to the API key and start again"
                ),
                other => anyhow::Error::new(other).context("the policy's [model] table"),
            })?;
        Ok(Arc::from(provider))
    }

    /// The planner and the executor of a session. A policy with one
    /// model gets one provider, used for both steps.
    ///
    /// # Arguments
    ///
    /// * `sign_in` - What [`Wiring::sign_in`] returned.
    ///
    /// # Returns
    ///
    /// The models, both drawing on the session's one token budget.
    ///
    /// # Errors
    ///
    /// As [`Wiring::provider`].
    pub fn models(&self, sign_in: Option<&Arc<TokenSource>>) -> anyhow::Result<Models> {
        let executor = self.provider(&self.targets.executor, sign_in)?;
        let planner = if self.targets.is_one_model() {
            Arc::clone(&executor)
        } else {
            self.provider(&self.targets.planner, sign_in)?
        };
        let model = |target: &ModelTarget, provider| LoopModel {
            provider,
            name: target.name.clone(),
            role: target.role,
            context_window: target.context_window,
        };
        Ok(Models {
            planner: model(&self.targets.planner, planner),
            executor: model(&self.targets.executor, executor),
            one_model: self.targets.is_one_model(),
        })
    }

    /// Whether the session has used the tokens `[limits] session_tokens`
    /// gives it, counted across both models.
    ///
    /// # Returns
    ///
    /// The tokens used and the limit once the limit is reached, `None`
    /// before.
    pub fn token_limit_reached(&self) -> Option<(u64, u64)> {
        let budget = self
            .budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (budget.used() >= budget.limit()).then(|| (budget.used(), budget.limit()))
    }

    /// Counts tokens against the session's limit, as a model request does.
    #[cfg(test)]
    pub(crate) fn spend_tokens(&self, tokens: u64) {
        self.budget.lock().expect("the budget").debit(tokens);
    }

    /// The policy's model names over one provider a test scripts.
    #[cfg(test)]
    pub(crate) fn one_model(&self, provider: Arc<dyn Provider>) -> Models {
        let target = &self.targets.executor;
        Models::one(provider, &target.name, target.context_window)
    }

    /// The tools of a session: the file tools, and `shell` when the policy
    /// lists commands, deciding each call under the policy's `[approvals]`.
    ///
    /// # Arguments
    ///
    /// * `prompt` - Asks a person about a file change or a command.
    ///
    /// # Returns
    ///
    /// The registry.
    pub fn registry(&self, prompt: Box<dyn PermissionPrompt>) -> ToolRegistry {
        let mut registry = ToolRegistry::with_builtins(prompt);
        registry.set_approvals(self.policy.policy.approvals);
        if let Some(allowlist) = &self.shell {
            registry.register(Box::new(ShellTool::new(allowlist.clone())));
        }
        registry
    }

    /// Where the tools run.
    ///
    /// # Returns
    ///
    /// A context rooted at the project, with the policy's refused and
    /// protected paths, the session's guard and an empty record of what
    /// the running task changed. A session builds one and shares it.
    pub fn tool_context(&self) -> ToolContext {
        ToolContext {
            workspace: self.workspace.clone(),
            guard: self.guard.clone(),
            changes: ChangeJournal::default(),
            ..ToolContext::new(self.cwd.clone())
        }
    }

    /// The loop settings of a session.
    ///
    /// # Returns
    ///
    /// The settings.
    pub fn loop_config(&self) -> LoopConfig {
        let rules = &self.policy.policy;
        LoopConfig {
            cwd: self.cwd.clone(),
            limits: Limits::for_session(rules.limits.session_tokens),
        }
    }
}

/// Wraps a provider so that it refuses every request once `gate` gives a
/// reason, as when the session log can no longer be written.
///
/// # Arguments
///
/// * `inner` - The provider.
/// * `gate` - The gate.
///
/// # Returns
///
/// The wrapped provider.
pub fn gated(inner: Arc<dyn Provider>, gate: Arc<dyn CallGate>) -> Arc<dyn Provider> {
    Arc::new(GatedProvider { inner, gate })
}

/// A provider that refuses every request once its gate gives a reason.
struct GatedProvider {
    inner: Arc<dyn Provider>,
    gate: Arc<dyn CallGate>,
}

impl Provider for GatedProvider {
    fn complete(&self, request: CompletionRequest) -> EventStream {
        match self.gate.refusal() {
            Some(detail) => Box::pin(futures_util::stream::once(async move {
                Err(ProviderError::Refused { detail })
            })),
            None => self.inner.complete(request),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
