//! `anvil setup`: the questions an administrator answers to get a policy
//! file, and what happens to the file afterwards.
//!
//! The wizard is plain lines over a reader and a writer: no full-screen
//! mode, no raw mode and no cursor control, so it works over a remote
//! session, and a test drives it with scripted answers. Everything it
//! does to the machine goes through [`World`], which a test replaces.
//!
//! The first question is where the models run: on a server the
//! organization hosts, or in a Microsoft Foundry resource. The three
//! steps after it differ; the rest are the same. For Foundry the wizard
//! contacts nothing: it has no policy yet that would allow an address.
//!
//! It is a convenience. Editing `policy.example.toml` by hand and
//! installing it with any tool gives the same result.

pub mod file;
pub mod lists;
pub mod system;

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anvil_core::provider::models::ServedModel;
use anvil_types::deny::DenyList;
use anvil_types::policy::model::{Api, Auth, ProviderKind, RoleModel, check_resource};
use anvil_types::policy::{
    self, ApprovalMode, ApprovalsPolicy, DEFAULT_SESSION_TOKENS, FilesPolicy, LimitsPolicy,
    LogsPolicy, ModelPolicy, POLICY_VERSION, Policy, RedactionPolicy, ShellPolicy, parse_endpoint,
};
use anvil_types::shell::{ShellMode, validate_shell};
use anyhow::{Context, bail};

use self::lists::{GIT_READ_ONLY, LANGUAGES, allow_list};

/// The endpoint offered first: a model server on this machine.
const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:8000/v1";

/// The key variable offered first; `policy.example.toml` names the same.
const DEFAULT_KEY_ENV: &str = "ANVIL_API_KEY";

/// The log folder offered first.
const DEFAULT_LOG_DIR: &str = r"C:\ProgramData\anvil\logs";

/// The context window offered when the server reports none: a small one,
/// so a wrong guess makes Anvil summarize early instead of overflowing.
const DEFAULT_CONTEXT_WINDOW: u32 = 32_768;

/// The context window offered for a Foundry planner deployment.
const FOUNDRY_PLANNER_WINDOW: u32 = 200_000;

/// The context window offered for a Foundry executor deployment.
const FOUNDRY_EXECUTOR_WINDOW: u32 = 128_000;

/// How many steps the wizard counts, on either path.
const STEPS: u8 = 10;

/// What a model endpoint answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probed {
    /// The base URL that answered: the address typed, or that with `/v1`.
    pub endpoint: String,
    /// The models it serves, in its order.
    pub models: Vec<ServedModel>,
}

/// What the wizard does to the outside world. [`system::System`] is the
/// real one; tests use a fake.
pub trait World {
    /// Whether an environment variable holds a key. The value itself
    /// never reaches the wizard.
    ///
    /// # Arguments
    ///
    /// * `env` - The variable's name.
    ///
    /// # Returns
    ///
    /// `true` when it is set to something.
    fn key_is_set(&self, env: &str) -> bool;

    /// Asks an endpoint which models it serves, at the address given and
    /// then at that address with `/v1`.
    ///
    /// # Arguments
    ///
    /// * `endpoint` - The base URL.
    /// * `key_env` - The variable whose value is sent as the key, when it
    ///   is set.
    ///
    /// # Errors
    ///
    /// One line saying why no model list came back.
    fn probe(&mut self, endpoint: &str, key_env: Option<&str>) -> Result<Probed, String>;

    /// Whether the Azure CLI is where its installer puts it on this
    /// machine. Nothing is started.
    ///
    /// # Returns
    ///
    /// `true` when `az.cmd` is at a standard location.
    fn azure_cli_installed(&self) -> bool;

    /// Creates the log folder when it is missing and proves a file can be
    /// added to it and appended to, leaving nothing behind.
    ///
    /// # Arguments
    ///
    /// * `dir` - The folder.
    ///
    /// # Errors
    ///
    /// One line saying what failed.
    fn test_log_folder(&mut self, dir: &Path) -> Result<(), String>;

    /// Whether this process may install the policy: an elevated terminal.
    ///
    /// # Returns
    ///
    /// `true` when elevated.
    fn is_elevated(&mut self) -> bool;

    /// Installs the policy: writes the file, makes Administrators the
    /// owner of it and of its folder, sets the access lists, then runs
    /// the ownership check a session runs at start.
    ///
    /// # Arguments
    ///
    /// * `path` - The policy file's place.
    /// * `text` - Its contents.
    ///
    /// # Errors
    ///
    /// One line saying which part failed.
    fn install(&mut self, path: &Path, text: &str) -> Result<(), String>;
}

/// Where the wizard may write.
#[derive(Debug, Clone)]
pub struct Request {
    /// The one path a session reads its policy from. The binary passes
    /// the fixed system path; a test passes a path of its own.
    pub system_path: PathBuf,
    /// `--output`: write the file here and install nothing.
    pub output: Option<PathBuf>,
    /// The current folder, where `policy.toml` goes when the terminal is
    /// not elevated and `--output` is not given.
    pub cwd: PathBuf,
}

/// The reader and the writer, with the few ways the wizard uses them.
struct Dialog<R, W> {
    input: R,
    out: W,
}

impl<R: BufRead, W: Write> Dialog<R, W> {
    /// Prints one line.
    fn say(&mut self, text: &str) -> anyhow::Result<()> {
        writeln!(self.out, "{text}").context("writing to the terminal")
    }

    /// Prints the heading of a step and its one-sentence explanation.
    fn step(&mut self, number: u8, title: &str, explanation: &str) -> anyhow::Result<()> {
        self.say(&format!("\nStep {number} of {STEPS}: {title}"))?;
        self.say(&format!("  {explanation}"))
    }

    /// Asks one question and returns the trimmed answer, or the default
    /// when the answer is empty.
    fn ask(&mut self, question: &str, default: Option<&str>) -> anyhow::Result<String> {
        match default {
            Some(default) => write!(self.out, "  {question} [{default}]: "),
            None => write!(self.out, "  {question}: "),
        }
        .and_then(|()| self.out.flush())
        .context("writing to the terminal")?;
        let mut line = String::new();
        let read = self
            .input
            .read_line(&mut line)
            .context("reading an answer")?;
        if read == 0 {
            bail!("the input ended before every question was answered; nothing was written");
        }
        let answer = line.trim();
        Ok(match default {
            Some(default) if answer.is_empty() => default.to_owned(),
            _ => answer.to_owned(),
        })
    }

    /// Asks until `accept` takes the answer, printing its reason each
    /// time it does not.
    fn ask_until<T>(
        &mut self,
        question: &str,
        default: Option<&str>,
        mut accept: impl FnMut(&str) -> Result<T, String>,
    ) -> anyhow::Result<T> {
        loop {
            let answer = self.ask(question, default)?;
            match accept(&answer) {
                Ok(value) => return Ok(value),
                Err(reason) => self.say(&format!("  Not accepted: {reason}."))?,
            }
        }
    }

    /// Asks a yes-or-no question.
    fn yes_no(&mut self, question: &str, default: bool) -> anyhow::Result<bool> {
        let default = if default { "yes" } else { "no" };
        self.ask_until(
            &format!("{question} (yes/no)"),
            Some(default),
            |answer| match answer.to_ascii_lowercase().as_str() {
                "y" | "yes" => Ok(true),
                "n" | "no" => Ok(false),
                _ => Err("answer yes or no".to_owned()),
            },
        )
    }
}

/// Runs the wizard.
///
/// # Arguments
///
/// * `input` - Where the answers come from, one line each.
/// * `out` - Where the questions go.
/// * `world` - What the wizard may do to the machine.
/// * `request` - Where it may write.
///
/// # Returns
///
/// The exit code: 0 when the policy was installed or the file written, 1
/// when the administrator declined or the installation failed.
///
/// # Errors
///
/// When the input ends before the last answer, the terminal cannot be
/// written to, or the file cannot be written.
pub fn run(
    input: impl BufRead,
    out: impl Write,
    world: &mut dyn World,
    request: &Request,
) -> anyhow::Result<i32> {
    let mut dialog = Dialog { input, out };
    dialog.say("Anvil setup")?;
    dialog.say("")?;
    dialog.say(
        "This asks for what the policy file holds: the one file that configures Anvil on this machine.",
    )?;
    dialog.say(
        "Press Enter to accept the answer shown in [brackets]. The policy file is written only when you confirm at the end; step 5 creates the log folder when you say yes there.",
    )?;

    let model = match ask_where(&mut dialog)? {
        ProviderKind::OpenAiCompatible => ask_hosted(&mut dialog, world)?,
        ProviderKind::AzureFoundry => ask_foundry(&mut dialog, world)?,
    };
    let logs = ask_log_folder(&mut dialog, world)?;
    let edits = ask_file_changes(&mut dialog)?;
    let (shell, commands) = ask_commands(&mut dialog)?;
    let deny = ask_denied_paths(&mut dialog)?;
    let session_tokens = ask_token_limit(&mut dialog)?;

    let policy = Policy {
        version: POLICY_VERSION,
        model,
        logs: LogsPolicy { dir: logs },
        approvals: ApprovalsPolicy { edits, commands },
        shell,
        files: FilesPolicy { deny },
        limits: LimitsPolicy { session_tokens },
        redaction: RedactionPolicy::default(),
    };
    review(&mut dialog, world, request, &policy)
}

/// Step 1: where the models run, which decides the next three steps.
fn ask_where<R: BufRead, W: Write>(dialog: &mut Dialog<R, W>) -> anyhow::Result<ProviderKind> {
    dialog.step(
        1,
        "Where the models run",
        "Anvil talks to a model server the organization hosts itself, or to the deployments of one Microsoft Foundry resource.",
    )?;
    dialog.say("    1. a server the organization hosts (OpenAI-compatible)")?;
    dialog.say("    2. Microsoft Foundry")?;
    dialog.ask_until("Choice", Some("1"), |answer| match answer {
        "1" => Ok(ProviderKind::OpenAiCompatible),
        "2" => Ok(ProviderKind::AzureFoundry),
        _ => Err("type 1 or 2".to_owned()),
    })
}

/// Steps 2 to 4 for a server the organization hosts: its address, its
/// key and its model.
fn ask_hosted<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    world: &mut dyn World,
) -> anyhow::Result<ModelPolicy> {
    let endpoint = ask_endpoint(dialog, DEFAULT_ENDPOINT)?;
    let api_key_env = ask_key(dialog, world)?;
    let (endpoint, name, context_window) =
        ask_model(dialog, world, endpoint, api_key_env.as_deref())?;
    Ok(ModelPolicy {
        api_key_env,
        ..ModelPolicy::openai_compatible(&endpoint, &name, context_window)
    })
}

/// Steps 2 to 4 for Microsoft Foundry: the resource, the sign-in and the
/// deployments. Nothing is contacted.
fn ask_foundry<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    world: &dyn World,
) -> anyhow::Result<ModelPolicy> {
    dialog.step(
        2,
        "Foundry resource",
        "The name of the Microsoft Foundry resource. Anvil builds the only addresses it may contact from this name.",
    )?;
    let resource = dialog.ask_until("Resource name", None, |answer| {
        check_resource(answer).map(|()| answer.to_owned())
    })?;
    let (auth, api_key_env, azure_cli) = ask_sign_in(dialog, world)?;
    let (planner, executor) = ask_deployments(dialog)?;
    let model = ModelPolicy {
        provider: ProviderKind::AzureFoundry,
        endpoint: None,
        resource: Some(resource),
        auth: Some(auth),
        name: None,
        context_window: None,
        api_key_env,
        azure_cli,
        planner: Some(planner),
        executor: Some(executor),
        // Only the keys that stay unset are taken from here.
        ..ModelPolicy::openai_compatible("", "", 0)
    };
    dialog.say(&format!(
        "  Anvil may contact {} and nothing else. This wizard does not contact Foundry; `anvil check` tests the deployments.",
        model.address_list()
    ))?;
    Ok(model)
}

/// Foundry step 3: Entra ID sign-in through the Azure CLI, or a static
/// key in an environment variable.
///
/// Returns the sign-in, the key variable and the path of `az.cmd` when it
/// is not at a standard location.
fn ask_sign_in<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    world: &dyn World,
) -> anyhow::Result<(Auth, Option<String>, Option<PathBuf>)> {
    dialog.step(
        3,
        "Sign-in",
        "`entra` signs each developer in with Entra ID through the Azure CLI (`az login`), and no key exists; `key` uses one static key from an environment variable.",
    )?;
    let auth = dialog.ask_until("Sign-in (entra/key)", Some("entra"), |answer| match answer
        .to_ascii_lowercase()
        .as_str()
    {
        "entra" => Ok(Auth::Entra),
        "key" => Ok(Auth::ApiKey),
        _ => Err("type entra or key".to_owned()),
    })?;
    if auth == Auth::ApiKey {
        let name = ask_key_variable(dialog)?;
        dialog.say(&format!(
            "  Each user sets {name} before starting Anvil. This wizard does not read it."
        ))?;
        return Ok((auth, Some(name), None));
    }
    if world.azure_cli_installed() {
        dialog.say(
            "  The Azure CLI is at its standard place on this machine. Each developer needs it there too, and runs `az login` once.",
        )?;
        return Ok((auth, None, None));
    }
    dialog.say(
        "  The Azure CLI is not at its standard place on this machine. Each developer needs it, and runs `az login` once.",
    )?;
    let azure_cli = dialog.ask_until(
        "Full path of az.cmd on developers' machines, or standard",
        Some("standard"),
        |answer| {
            if answer.eq_ignore_ascii_case("standard") {
                return Ok(None);
            }
            let path = PathBuf::from(answer);
            let named = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("az.cmd"));
            if path.is_absolute() && named {
                Ok(Some(path))
            } else {
                Err("type the absolute path of the file az.cmd, or standard".to_owned())
            }
        },
    )?;
    Ok((auth, None, azure_cli))
}

/// Foundry step 4: the planner deployment and the executor deployment.
fn ask_deployments<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
) -> anyhow::Result<(RoleModel, RoleModel)> {
    dialog.step(
        4,
        "Deployments",
        "A planner deployment writes the plan and an executor deployment builds it. The route is `claude` for a Claude model and `openai` for every other model.",
    )?;
    let planner = ask_deployment(dialog, "Planner", Api::Anthropic, FOUNDRY_PLANNER_WINDOW)?;
    if !dialog.yes_no("Build with a second, cheaper deployment?", true)? {
        dialog.say("  One deployment does both steps.")?;
        return Ok((planner.clone(), planner));
    }
    let executor = ask_deployment(dialog, "Executor", Api::Openai, FOUNDRY_EXECUTOR_WINDOW)?;
    Ok((planner, executor))
}

/// Asks for one deployment: its name, its route and its context window.
fn ask_deployment<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    role: &str,
    route: Api,
    window: u32,
) -> anyhow::Result<RoleModel> {
    let deployment = dialog.ask_until(&format!("{role} deployment name"), None, |answer| {
        if answer.is_empty() {
            Err("a deployment name is needed".to_owned())
        } else {
            Ok(answer.to_owned())
        }
    })?;
    let default = match route {
        Api::Anthropic => "claude",
        Api::Openai => "openai",
    };
    let api = dialog.ask_until(
        &format!("{role} route (claude/openai)"),
        Some(default),
        |answer| match answer.to_ascii_lowercase().as_str() {
            "claude" => Ok(Api::Anthropic),
            "openai" => Ok(Api::Openai),
            _ => Err("type claude or openai".to_owned()),
        },
    )?;
    let default = window.to_string();
    let context_window = dialog.ask_until(
        &format!("{role} context window, in tokens"),
        Some(&default),
        |answer| {
            answer
                .parse::<u32>()
                .ok()
                .filter(|size| *size > 0)
                .ok_or_else(|| "type a whole number greater than 0".to_owned())
        },
    )?;
    Ok(RoleModel {
        api,
        deployment,
        context_window,
    })
}

/// Checks an endpoint answer the way the policy does.
fn endpoint_answer(answer: &str) -> Result<String, String> {
    let parts = parse_endpoint(answer)?;
    if !parts.tls && !parts.is_loopback() {
        return Err(
            "plain http is accepted only for this machine (localhost, 127.0.0.0/8 or [::1]), because the requests and the key would cross the network unencrypted; use an https address"
                .to_owned(),
        );
    }
    Ok(answer.trim_end_matches('/').to_owned())
}

/// Step 2: the model endpoint's address.
fn ask_endpoint<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    default: &str,
) -> anyhow::Result<String> {
    dialog.step(
        2,
        "Model endpoint",
        "The one address Anvil may contact: the base URL of the OpenAI-compatible server that runs the model.",
    )?;
    dialog.ask_until("Endpoint", Some(default), endpoint_answer)
}

/// Step 3: whether the endpoint needs a key, and the variable that holds
/// it. The key itself is never asked for.
fn ask_key<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    world: &dyn World,
) -> anyhow::Result<Option<String>> {
    dialog.step(
        3,
        "API key",
        "Anvil reads the key from an environment variable each time it starts; this wizard never asks for the key and never stores it.",
    )?;
    if !dialog.yes_no("Does the endpoint need a key?", true)? {
        return Ok(None);
    }
    let name = ask_key_variable(dialog)?;
    if world.key_is_set(&name) {
        dialog.say(&format!(
            "  {name} is set in this terminal. It is sent to the endpoint in the next step and is not shown or stored."
        ))?;
    } else {
        dialog.say(&format!(
            "  {name} is not set in this terminal, so the endpoint is asked without a key. Each user sets it before starting Anvil."
        ))?;
    }
    Ok(Some(name))
}

/// Asks for the name of the environment variable that holds the key.
fn ask_key_variable<R: BufRead, W: Write>(dialog: &mut Dialog<R, W>) -> anyhow::Result<String> {
    dialog.ask_until(
        "Name of the environment variable that holds the key",
        Some(DEFAULT_KEY_ENV),
        |answer| {
            let usable = !answer.is_empty()
                && answer
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if usable {
                Ok(answer.to_owned())
            } else {
                Err(
                    "a variable name holds letters, digits and `_` only; type the name of the variable, never the key"
                        .to_owned(),
                )
            }
        },
    )
}

/// Step 4: asks the endpoint for its models and lets the administrator
/// pick one, or takes the name by hand when the endpoint does not answer.
///
/// Returns the endpoint that answered, the model name and its context
/// window.
fn ask_model<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    world: &mut dyn World,
    mut endpoint: String,
    key_env: Option<&str>,
) -> anyhow::Result<(String, String, u32)> {
    dialog.step(
        4,
        "Model",
        "The wizard sets up one model; the endpoint is asked which models it serves.",
    )?;
    loop {
        dialog.say(&format!("  Asking {endpoint} for its models ..."))?;
        let reason = match world.probe(&endpoint, key_env) {
            Ok(probed) => {
                if probed.endpoint != endpoint {
                    dialog.say(&format!(
                        "  The server answers at {}; that address goes into the policy.",
                        probed.endpoint
                    ))?;
                }
                let model = choose_model(dialog, &probed.models)?;
                let context_window = match model.context_window {
                    Some(size) => {
                        dialog.say(&format!(
                            "  The server reports a context window of {size} tokens for {}.",
                            model.id
                        ))?;
                        size
                    }
                    None => ask_context_window(dialog)?,
                };
                return Ok((probed.endpoint, model.id, context_window));
            }
            Err(reason) => reason,
        };
        dialog.say(&format!("  The endpoint did not list its models: {reason}"))?;
        dialog.say("    1. try again")?;
        dialog.say("    2. type another address")?;
        dialog.say("    3. continue and type the model name by hand")?;
        let choice = dialog.ask_until("Choice", Some("1"), |answer| match answer {
            "1" | "2" | "3" => Ok(answer.to_owned()),
            _ => Err("type 1, 2 or 3".to_owned()),
        })?;
        match choice.as_str() {
            "2" => {
                endpoint = dialog.ask_until("Endpoint", Some(&endpoint), endpoint_answer)?;
            }
            "3" => {
                let name =
                    dialog.ask_until("Model name, as the server expects it", None, |answer| {
                        if answer.is_empty() {
                            Err("a model name is needed".to_owned())
                        } else {
                            Ok(answer.to_owned())
                        }
                    })?;
                let context_window = ask_context_window(dialog)?;
                return Ok((endpoint, name, context_window));
            }
            _ => {}
        }
    }
}

/// Lists the served models and takes one by its number.
fn choose_model<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    models: &[ServedModel],
) -> anyhow::Result<ServedModel> {
    dialog.say("  It serves:")?;
    for (index, model) in models.iter().enumerate() {
        let context = model
            .context_window
            .map(|size| format!(" (context window {size})"))
            .unwrap_or_default();
        dialog.say(&format!("    {}. {}{context}", index + 1, model.id))?;
    }
    dialog.ask_until("Model, by number", Some("1"), |answer| {
        answer
            .parse::<usize>()
            .ok()
            .and_then(|number| models.get(number.checked_sub(1)?))
            .cloned()
            .ok_or_else(|| format!("type a number from 1 to {}", models.len()))
    })
}

/// Asks for the context window when the server reports none.
fn ask_context_window<R: BufRead, W: Write>(dialog: &mut Dialog<R, W>) -> anyhow::Result<u32> {
    let default = DEFAULT_CONTEXT_WINDOW.to_string();
    dialog.ask_until(
        "Context window of the model, in tokens",
        Some(&default),
        |answer| {
            answer
                .parse::<u32>()
                .ok()
                .filter(|size| *size > 0)
                .ok_or_else(|| "type a whole number greater than 0".to_owned())
        },
    )
}

/// Step 5: the log folder, created and tested when asked.
fn ask_log_folder<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    world: &mut dyn World,
) -> anyhow::Result<PathBuf> {
    dialog.step(
        5,
        "Log folder",
        "Each session writes one log here; logs hold requests, plans and file contents, so the folder should let users add files but not change or delete them.",
    )?;
    loop {
        let dir = dialog.ask_until("Log folder", Some(DEFAULT_LOG_DIR), |answer| {
            let dir = PathBuf::from(answer);
            if dir.is_absolute() {
                Ok(dir)
            } else {
                Err("type an absolute path, such as C:\\ProgramData\\anvil\\logs or \\\\server\\share\\anvil".to_owned())
            }
        })?;
        if !dialog.yes_no(
            "Create the folder if it is missing and test that a file can be added there?",
            true,
        )? {
            dialog.say("  Not tested. `anvil check` tests it on each user's machine.")?;
            return Ok(dir);
        }
        match world.test_log_folder(&dir) {
            Ok(()) => {
                dialog.say(&format!(
                    "  {} takes a new file; the test file is gone again.",
                    dir.display()
                ))?;
                return Ok(dir);
            }
            Err(reason) => dialog.say(&format!(
                "  Not accepted: {} did not take a file: {reason}. Type another folder, or answer no to the test to keep this one.",
                dir.display()
            ))?,
        }
    }
}

/// Reads `each` or `plan`.
fn approval_answer(answer: &str) -> Result<ApprovalMode, String> {
    match answer.to_ascii_lowercase().as_str() {
        "each" => Ok(ApprovalMode::Each),
        "plan" => Ok(ApprovalMode::Plan),
        _ => Err("type each or plan".to_owned()),
    }
}

/// Step 6: when a person is asked about a file change.
fn ask_file_changes<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
) -> anyhow::Result<ApprovalMode> {
    dialog.step(
        6,
        "File changes",
        "`each` asks a person before every file change; `plan` lets an approved plan cover the files it names, and asks about every other file.",
    )?;
    dialog.ask_until("File changes (each/plan)", Some("each"), approval_answer)
}

/// Reads the ticked languages: `none`, or numbers separated by commas.
fn languages_answer(answer: &str) -> Result<Vec<usize>, String> {
    if answer.is_empty() || answer.eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }
    let mut ticked = Vec::new();
    for part in answer.split(',') {
        let index = part
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|number| number.checked_sub(1))
            .filter(|index| *index < LANGUAGES.len())
            .ok_or_else(|| {
                format!(
                    "type numbers from 1 to {} separated by commas, or none",
                    LANGUAGES.len()
                )
            })?;
        if !ticked.contains(&index) {
            ticked.push(index);
        }
    }
    Ok(ticked)
}

/// Step 7: which commands exist, and when a person is asked about one.
fn ask_commands<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
) -> anyhow::Result<(ShellPolicy, ApprovalMode)> {
    dialog.step(
        7,
        "Commands",
        "`on` lets the model run the commands on a fixed list and nothing else; `off` means Anvil runs no command at all.",
    )?;
    dialog.say(&format!(
        "  The list always holds read-only git: {}.",
        GIT_READ_ONLY.join(", ")
    ))?;
    dialog.say(
        "  The risk that remains: an allowed program runs with the user's rights and a test file is code the model can write; Anvil controls which program starts and with which arguments, not what it then does.",
    )?;
    let on = dialog.ask_until("Commands (on/off)", Some("on"), |answer| {
        match answer.to_ascii_lowercase().as_str() {
            "on" => Ok(true),
            "off" => Ok(false),
            _ => Err("type on or off".to_owned()),
        }
    })?;
    if !on {
        return Ok((ShellPolicy::default(), ApprovalMode::Each));
    }
    dialog.say(
        "  Test and lint commands can be added for each language. None of them downloads or installs packages by name:",
    )?;
    for (index, language) in LANGUAGES.iter().enumerate() {
        dialog.say(&format!(
            "    {}. {}: {}",
            index + 1,
            language.name,
            language.commands.join(", ")
        ))?;
    }
    let ticked = dialog.ask_until(
        "Languages, as numbers separated by commas",
        Some("none"),
        languages_answer,
    )?;
    let allow = allow_list(&ticked);
    validate_shell(ShellMode::Allowlist, &allow)
        .map_err(|reason| anyhow::anyhow!("a ready-made command list is not valid: {reason}"))?;
    dialog.say(&format!("  Allowed commands: {}.", allow.join(", ")))?;
    dialog.say(
        "  `each` asks a person before every command; `plan` lets an approved plan cover the exact commands it names, and asks about every other command.",
    )?;
    let commands = dialog.ask_until("Commands (each/plan)", Some("each"), approval_answer)?;
    Ok((
        ShellPolicy {
            mode: ShellMode::Allowlist,
            allow,
            rules: Vec::new(),
        },
        commands,
    ))
}

/// Step 8: extra paths that are never read.
fn ask_denied_paths<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
) -> anyhow::Result<Vec<String>> {
    dialog.step(
        8,
        "Files never read",
        "Key and credential files are never read; add patterns for more, written like .gitignore lines and separated by commas, such as *.kdbx, private/**.",
    )?;
    dialog.ask_until("Extra patterns", Some("none"), |answer| {
        if answer.is_empty() || answer.eq_ignore_ascii_case("none") {
            return Ok(Vec::new());
        }
        let patterns: Vec<String> = answer
            .split(',')
            .map(|pattern| pattern.trim().to_owned())
            .filter(|pattern| !pattern.is_empty())
            .collect();
        DenyList::parse(&patterns)?;
        Ok(patterns)
    })
}

/// Step 9: the session token limit.
fn ask_token_limit<R: BufRead, W: Write>(dialog: &mut Dialog<R, W>) -> anyhow::Result<u64> {
    dialog.step(
        9,
        "Session token limit",
        "A session stops after this many tokens, which bounds what one session can cost.",
    )?;
    let default = DEFAULT_SESSION_TOKENS.to_string();
    dialog.ask_until("Tokens for one session", Some(&default), |answer| {
        answer
            .parse::<u64>()
            .ok()
            .filter(|tokens| *tokens > 0)
            .ok_or_else(|| "type a whole number greater than 0".to_owned())
    })
}

/// Step 10: shows the finished file, then installs it or writes it where
/// asked, after a confirmation. An existing policy is never replaced
/// without showing the differences and asking.
fn review<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    world: &mut dyn World,
    request: &Request,
    policy: &Policy,
) -> anyhow::Result<i32> {
    let text = file::render(policy);
    let checked = policy::parse(&text, &request.system_path)
        .map_err(|error| anyhow::anyhow!("the answers do not make a valid policy: {error}"))?;
    debug_assert!(
        checked == *policy,
        "the written file reads back as the policy"
    );
    dialog.step(
        10,
        "Review",
        "This is the whole policy file; read it before it is written.",
    )?;
    dialog.say("")?;
    dialog.say("----- policy.toml -----")?;
    dialog.say(text.trim_end_matches('\n'))?;
    dialog.say("-----------------------")?;
    dialog.say("")?;
    dialog.say(&format!("  In plain words: {}", checked.summary()))?;
    for note in checked.notes() {
        dialog.say(&format!("  Note: {note}."))?;
    }

    let installing = request.output.is_none() && world.is_elevated();
    let target = match &request.output {
        Some(path) => path.clone(),
        None if installing => request.system_path.clone(),
        None => request.cwd.join(policy::POLICY_FILE),
    };
    let mut asked = false;
    if matches!(
        describe_existing(dialog, &target, &text)?,
        Existing::Differs
    ) {
        asked = true;
        if !dialog.yes_no(&format!("Replace {}?", target.display()), false)? {
            dialog.say(&format!(
                "  {} is unchanged. Nothing was written.",
                target.display()
            ))?;
            return Ok(1);
        }
    }
    if target != request.system_path {
        // The printed commands would replace the installed policy, so
        // the administrator sees what would change there as well.
        describe_existing(dialog, &request.system_path, &text)?;
    }
    if !asked {
        let question = if installing {
            format!("Install this policy at {}?", target.display())
        } else {
            format!("Write this policy to {}?", target.display())
        };
        if !dialog.yes_no(&question, true)? {
            dialog.say("  Nothing was written.")?;
            return Ok(1);
        }
    }

    if installing {
        return match world.install(&target, &text) {
            Ok(()) => {
                dialog.say(&format!(
                    "  Installed {}. The ownership check passes: only Administrators and SYSTEM can change the file and its folder.",
                    target.display()
                ))?;
                log_folder_note(dialog, policy, &request.system_path)?;
                dialog.say(
                    "  Run `anvil check` to test the models, the key or sign-in, and the log folder.",
                )?;
                Ok(0)
            }
            Err(reason) => {
                dialog.say(&format!(
                    "  The policy is not installed correctly: {reason}"
                ))?;
                dialog
                    .say("  Anvil does not start until `anvil check` passes its ownership row.")?;
                Ok(1)
            }
        };
    }
    anvil_types::private_fs::write(&target, &text)
        .with_context(|| format!("writing {}", target.display()))?;
    dialog.say(&format!(
        "  Wrote {}. Nothing is installed yet.",
        target.display()
    ))?;
    dialog.say("  To install it, review the file, then run these in an elevated PowerShell:")?;
    dialog.say("")?;
    for command in install_commands(&target, &request.system_path) {
        dialog.say(&format!("    {command}"))?;
    }
    dialog.say("")?;
    log_folder_note(dialog, policy, &request.system_path)?;
    Ok(0)
}

/// What stands at a path the new policy would replace.
enum Existing {
    /// No file.
    Missing,
    /// A file with exactly the new text.
    Same,
    /// A file with other contents; its differences were shown.
    Differs,
}

/// Says what is at `path` now: whether it is a valid policy, and how the
/// new text differs from it, line by line.
fn describe_existing<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    path: &Path,
    new: &str,
) -> anyhow::Result<Existing> {
    let old = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Existing::Missing),
        Err(error) => {
            dialog.say(&format!(
                "  There is a file at {} that cannot be read: {error}.",
                path.display()
            ))?;
            return Ok(Existing::Differs);
        }
    };
    if old == new {
        dialog.say(&format!(
            "  {} holds exactly this policy already.",
            path.display()
        ))?;
        return Ok(Existing::Same);
    }
    match policy::parse(&old, path) {
        Ok(_) => dialog.say(&format!("  A valid policy is at {} now.", path.display()))?,
        Err(error) => dialog.say(&format!("  The file there now cannot be used: {error}."))?,
    }
    dialog.say("  Differences, line by line (- the file there now, + the new policy):")?;
    dialog.say("")?;
    let diff = similar::TextDiff::from_lines(old.as_str(), new);
    let shown = diff
        .unified_diff()
        .context_radius(2)
        .header("there now", "new")
        .to_string();
    dialog.say(shown.trim_end_matches('\n'))?;
    dialog.say("")?;
    Ok(Existing::Differs)
}

/// Says that a log folder inside the policy folder needs a grant of its
/// own, because the policy folder lets users read and nothing more.
fn log_folder_note<R: BufRead, W: Write>(
    dialog: &mut Dialog<R, W>,
    policy: &Policy,
    system_path: &Path,
) -> anyhow::Result<()> {
    let inside = system_path
        .parent()
        .is_some_and(|folder| policy.logs.dir.starts_with(folder));
    if inside {
        dialog.say(&format!(
            "  The log folder {} is inside the policy folder, where users can only read. Give users the right to add files there; docs/SETUP.md has the command.",
            policy.logs.dir.display()
        ))?;
    }
    Ok(())
}

/// The commands that install a written policy file, for an elevated
/// PowerShell: make the folder, copy the file, set the owner and the
/// access lists with exactly the `icacls` runs the wizard itself uses,
/// then check.
///
/// # Arguments
///
/// * `written` - The file the wizard wrote.
/// * `system_path` - Where a session reads its policy from.
///
/// # Returns
///
/// One command per line, in order.
pub fn install_commands(written: &Path, system_path: &Path) -> Vec<String> {
    // A switch such as /setowner is passed as it is; everything else is a
    // PowerShell single-quoted string, whatever characters it holds.
    let quoted = |text: &str| {
        if text.starts_with('/') {
            text.to_owned()
        } else {
            format!("'{}'", text.replace('\'', "''"))
        }
    };
    let folder = system_path.parent().unwrap_or(system_path);
    let mut commands = vec![
        format!(
            "New-Item -ItemType Directory -Force {}",
            quoted(&folder.display().to_string())
        ),
        format!(
            "Copy-Item -LiteralPath {} -Destination {}",
            quoted(&written.display().to_string()),
            quoted(&system_path.display().to_string())
        ),
    ];
    for step in system::icacls_steps(folder, system_path) {
        let arguments: Vec<String> = step.iter().map(|argument| quoted(argument)).collect();
        commands.push(format!("icacls.exe {}", arguments.join(" ")));
    }
    commands.push("anvil check".to_owned());
    commands
}

#[cfg(test)]
mod tests;
