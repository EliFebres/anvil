//! `anvil`: a coding agent harness for open-weight models in regulated,
//! restricted-network environments. Argument parsing and wiring only.

#[cfg(not(windows))]
compile_error!("Anvil supports Windows only.");

mod audit;
mod cli;
mod commands;
mod doctor;
mod frontend;
mod logging;
mod memory;
mod policy;
mod session_lock;
#[cfg(test)]
mod session_tests;
mod setup;
mod trust;
mod tui;
mod usage;
mod wiring;

use crossterm::tty::IsTty;
use std::path::PathBuf;
use std::sync::Arc;

use anvil_types::dotenv;
use anvil_types::policy::LoadedPolicy;
use clap::Parser;

use crate::cli::{AuditCommand, Cli, Command, PolicyCommand};
use crate::wiring::{ProjectAccess, Wiring, home_dir};

/// Exit code for configuration and setup errors.
const SETUP_FAILURE: i32 = 1;

/// Where the process runs and which `.env` files it loaded.
struct Env {
    /// The project root.
    cwd: PathBuf,
    /// The home directory, if known.
    home: Option<PathBuf>,
    /// The `.env` files anvil loads, present or not: only the user's own.
    env_files: Vec<PathBuf>,
    /// The `.env` files that existed and were loaded.
    loaded_env: Vec<PathBuf>,
    /// The managed policy, when one is installed.
    policy: Option<Arc<LoadedPolicy>>,
}

fn main() {
    let cli = Cli::parse();
    let code = match start(cli) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            SETUP_FAILURE
        }
    };
    std::process::exit(code);
}

/// Why `anvil run` cannot start here, if it cannot.
///
/// A session needs a person: the plan is approved and tool calls are
/// answered in the full-screen UI, which needs a terminal on both ends.
///
/// # Arguments
///
/// * `stdin_is_terminal` - Whether standard input is a terminal.
/// * `stdout_is_terminal` - Whether standard output is a terminal.
/// * `term` - The value of `TERM`, if set.
///
/// # Returns
///
/// The reason, or `None` when a session can start.
fn run_refusal(
    stdin_is_terminal: bool,
    stdout_is_terminal: bool,
    term: Option<&str>,
) -> Option<String> {
    let reason = if !stdin_is_terminal {
        "standard input is not a terminal"
    } else if !stdout_is_terminal {
        "standard output is not a terminal"
    } else if term == Some("dumb") {
        "TERM=dumb cannot show the full-screen UI"
    } else {
        return None;
    };
    Some(format!(
        "`anvil run` needs a terminal: {reason}. A person approves the plan and answers each permission prompt, so there is no unattended mode; no session was started"
    ))
}

/// Loads the managed policy, loads the user's `.env` file, then starts the
/// runtime and runs the command.
///
/// The policy comes first: when it exists but cannot be used, anvil stops
/// before it touches anything. `anvil run` then stops when there is no
/// terminal, before a log file or a session folder exists. The `.env`
/// file is loaded before any thread exists: filling the environment is
/// only sound while the process is single-threaded, and the log filter
/// (`ANVIL_LOG`) may come from a `.env` file. Only the commands that print
/// lines log to the console, because the full-screen UI must not share
/// stderr with the console log.
fn start(cli: Cli) -> anyhow::Result<i32> {
    let policy = policy::load_system()?.map(Arc::new);
    let runs_a_session = matches!(cli.command, Command::Run { .. });
    if runs_a_session
        && let Some(reason) = run_refusal(
            // A console, not a pipe that is merely named like a terminal:
            // the standard library's test accepts the pipes Git Bash uses.
            std::io::stdin().is_tty(),
            std::io::stdout().is_tty(),
            std::env::var("TERM").ok().as_deref(),
        )
    {
        anyhow::bail!(reason);
    }
    let env = load_env(std::env::current_dir()?, home_dir(), policy)?;
    let _log_guard = logging::init(&env.cwd, !runs_a_session);
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(dispatch(cli, env))
}

/// Loads the user's `.env` file into the process environment and describes
/// where the process runs. Call it before any thread exists.
///
/// # Arguments
///
/// * `cwd` - The project root.
/// * `home` - The home directory, if known.
/// * `policy` - The managed policy, when one is installed.
///
/// # Errors
///
/// When the `.env` file exists but cannot be read or parsed.
fn load_env(
    cwd: PathBuf,
    home: Option<PathBuf>,
    policy: Option<Arc<LoadedPolicy>>,
) -> anyhow::Result<Env> {
    let env_files = dotenv::env_files(home.as_deref());
    let loaded_env = dotenv::load(&env_files)?;
    Ok(Env {
        cwd,
        home,
        env_files,
        loaded_env,
        policy,
    })
}

/// The wiring for a command that works in the repository: the user's
/// configuration, the repository's tightening rules, and what the
/// repository ships when the user trusts it.
///
/// # Arguments
///
/// * `env` - Where the process runs.
/// * `ask_trust` - Whether a person is at the terminal to answer the trust
///   prompt; without one an undecided repository stays untrusted.
///
/// # Returns
///
/// The wiring.
///
/// # Errors
///
/// When the configuration, the repository's rules or the trust file are
/// malformed, or when the egress rules refuse an endpoint the
/// configuration names.
fn project_wiring(env: &Env, ask_trust: bool) -> anyhow::Result<Wiring> {
    let wiring = unchecked_wiring(env, ask_trust)?;
    wiring.check_endpoints()?;
    Ok(wiring)
}

/// [`project_wiring`] without the endpoint check, for `anvil doctor`, which
/// reports a refused endpoint as a row instead of stopping.
fn unchecked_wiring(env: &Env, ask_trust: bool) -> anyhow::Result<Wiring> {
    let home = env.home.as_deref();
    let loaded = anvil_types::config::load(home)?;
    if let Some(policy) = &env.policy {
        policy::check_config(policy, &loaded)?;
    }
    check_plain_http(env.policy.as_deref(), &loaded)?;
    let rules = anvil_types::project::load(&env.cwd)?;
    for line in &rules.ignored {
        eprintln!("warning: {line}");
    }
    let allow_trust = anvil_types::policy::allows_project_trust(env.policy.as_deref());
    let trusted = trust::decide(&env.cwd, home, ask_trust, allow_trust)?;
    let project = ProjectAccess { trusted, rules };
    let wiring = Wiring::new_in(env.cwd.clone(), env.home.clone(), loaded.config, project)?;
    match &env.policy {
        Some(policy) => wiring.with_policy(Arc::clone(policy)),
        None => Ok(wiring),
    }
}

/// Applies the plain-http rule to every provider as soon as the
/// configuration loads, for every command that reads it, `anvil doctor`
/// included; each request is checked again when it is sent.
///
/// # Arguments
///
/// * `policy` - The policy, if any: its `require_tls` decides; otherwise
///   loopback and the user's `[network] allow_http_hosts`.
/// * `loaded` - The configuration.
///
/// # Errors
///
/// When a provider's `base_url` uses plain http to a host the rule does
/// not allow, naming the provider and the file.
fn check_plain_http(
    policy: Option<&LoadedPolicy>,
    loaded: &anvil_types::config::LoadedConfig,
) -> anyhow::Result<()> {
    use anvil_core::provider::Egress;
    use anvil_types::Protocol;
    use anyhow::Context;
    let config = &loaded.config;
    let providers = || {
        config
            .providers
            .iter()
            .filter(|(_, entry)| entry.protocol != Protocol::Fake)
    };
    let egress = match policy {
        Some(loaded) => Egress::from_policy(&loaded.policy.network),
        None => Egress::personal(
            providers().map(|(_, entry)| entry.base_url.as_str()),
            config.network.allow_http_hosts.clone(),
        ),
    };
    let source = loaded.sources.last().map_or_else(
        || "the configuration".to_owned(),
        |p| p.display().to_string(),
    );
    for (name, entry) in providers() {
        egress
            .check(&entry.base_url)
            .with_context(|| format!("provider `{name}` in {source}"))?;
    }
    Ok(())
}

/// The egress rules `anvil setup --endpoint` probes under: the policy's,
/// or unmanaged mode allowing the URL the user typed, with their own http
/// hosts if a configuration already exists.
fn setup_egress(env: &Env, url: &str) -> anvil_core::provider::Egress {
    use anvil_core::provider::Egress;
    if let Some(loaded) = &env.policy {
        return Egress::from_policy(&loaded.policy.network);
    }
    let hosts = anvil_types::config::load(env.home.as_deref())
        .map(|loaded| loaded.config.network.allow_http_hosts)
        .unwrap_or_default();
    Egress::personal([url], hosts)
}

/// Prepares a session: deletes this repository's session folders older
/// than the policy's `retention_days`. The full-screen UI shows which
/// policy is in force on its startup screen.
fn before_session(wiring: &Wiring) {
    let Some(days) = wiring
        .policy
        .as_ref()
        .and_then(|loaded| loaded.policy.data.retention_days)
    else {
        return;
    };
    let removed =
        policy::prune_sessions(&wiring.sessions_root(), days, std::time::SystemTime::now());
    if removed > 0 {
        eprintln!("note: removed {removed} session folder(s) older than {days} day(s)");
    }
}

/// Runs the chosen command and returns its exit code.
async fn dispatch(cli: Cli, env: Env) -> anyhow::Result<i32> {
    let home = env.home.as_deref();
    match cli.command {
        Command::Setup {
            endpoint,
            model,
            key_env,
        } => match endpoint {
            Some(url) => {
                let egress = setup_egress(&env, &url);
                let args = setup::endpoint::EndpointArgs {
                    url: &url,
                    model: model.as_deref(),
                    key_env: key_env
                        .as_deref()
                        .unwrap_or(setup::endpoint::DEFAULT_KEY_ENV),
                };
                setup::endpoint::run(home, args, &egress).await
            }
            None if env.policy.is_some() => anyhow::bail!(
                "a managed policy is installed; run `anvil setup --endpoint <url>` with an allowed endpoint instead of writing the example provider"
            ),
            None => setup::run(home),
        },
        Command::Policy {
            command: PolicyCommand::Check { file, ownership },
        } => {
            let (text, code) = policy::check_file(&file, ownership);
            print!("{text}");
            Ok(code)
        }
        Command::Audit {
            command: AuditCommand::Verify { target, mirror },
        } => {
            let root = policy::sessions_root(&env.cwd, env.policy.as_deref());
            let mirror_dir = anvil_types::policy::audit_settings(env.policy.as_deref()).mirror_dir;
            audit::verify_command(&root, &target, mirror, mirror_dir.as_deref())
        }
        Command::Doctor { egress: true } => {
            let wiring = unchecked_wiring(&env, false)?;
            let report = doctor::egress(&wiring);
            print!("{}", report.render());
            Ok(i32::from(report.failures() > 0))
        }
        Command::Doctor { egress: false } => {
            let wiring = unchecked_wiring(&env, false)?;
            let options = doctor::Options {
                env_files: &env.env_files,
                loaded_env: &env.loaded_env,
            };
            doctor::run(&wiring, options).await
        }
        Command::Run { task } => {
            let wiring = project_wiring(&env, true)?;
            before_session(&wiring);
            commands::run_task(&wiring, task.join(" ")).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    /// A repository with a deny rule and an instruction file, trusted by
    /// the user, and a user configuration; plus a policy with `extra`.
    fn env(dir: &Path, extra: &str) -> Env {
        let project = dir.join("repo");
        let home = dir.join("home");
        write(
            &project.join(".anvil").join("permissions.toml"),
            "deny = [\"shell\"]\n",
        );
        write(&project.join("CLAUDE.md"), "rules");
        write(
            &home.join(".anvil").join("config.toml"),
            anvil_types::config::CONFIG_TEMPLATE,
        );
        let mut store = anvil_types::trust::TrustStore::default();
        store.set(
            &project,
            anvil_types::trust::TrustDecision::Trusted,
            &trust::fingerprint(&project),
        );
        store.save(&home).expect("trust saved");
        let policy_path = dir.join("policy.toml");
        write(
            &policy_path,
            &format!(
                "version = 1\n[network]\nallowed_hosts = [\"models.internal.example:443\"]\n{extra}"
            ),
        );
        let policy = policy::load_from(&policy_path)
            .expect("valid")
            .map(Arc::new);
        Env {
            cwd: project,
            home: Some(home),
            env_files: Vec::new(),
            loaded_env: Vec::new(),
            policy,
        }
    }

    #[test]
    fn without_allow_trust_nothing_the_repository_ships_loads_but_its_rules_apply() {
        let dir = tempfile::tempdir().expect("dir");
        let open = project_wiring(&env(dir.path(), "[projects]\nallow_trust = true\n"), false)
            .expect("wiring");
        assert!(open.project.trusted, "the user's trust decision counts");
        assert_eq!(open.project.rules.deny, ["shell"]);

        let dir = tempfile::tempdir().expect("dir");
        let off = project_wiring(&env(dir.path(), ""), false).expect("wiring");
        assert!(!off.project.trusted, "the policy forbids trust by default");
        assert_eq!(off.trusted_root(), None);
        assert_eq!(
            off.project.rules.deny,
            ["shell"],
            "the repository's tightening rules still apply"
        );
    }

    /// The shipped template with its example provider moved to `base_url`.
    fn config_with_endpoint(base_url: &str) -> String {
        anvil_types::config::CONFIG_TEMPLATE.replace("https://models.internal.example/v1", base_url)
    }

    #[test]
    fn plain_http_to_a_lan_provider_is_refused_when_the_configuration_loads() {
        let dir = tempfile::tempdir().expect("dir");
        let home = dir.path().join("home");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("mkdir");
        let unmanaged = |config: &str| {
            write(&home.join(".anvil").join("config.toml"), config);
            let env = Env {
                cwd: project.clone(),
                home: Some(home.clone()),
                env_files: Vec::new(),
                loaded_env: Vec::new(),
                policy: None,
            };
            unchecked_wiring(&env, false).map(|_| ())
        };
        let lan = config_with_endpoint("http://10.0.0.5:8000/v1");
        let error = unmanaged(&lan).expect_err("refused at load");
        let text = format!("{error:#}");
        assert!(
            text.contains("plain http") && text.contains("10.0.0.5"),
            "{text}"
        );
        let listed = format!("{lan}\n[network]\nallow_http_hosts = [\"10.0.0.5\"]\n");
        assert!(unmanaged(&listed).is_ok(), "the user may name a LAN host");
        let local = config_with_endpoint("http://127.0.0.1:8000/v1");
        assert!(unmanaged(&local).is_ok(), "loopback needs no listing");

        let dir = tempfile::tempdir().expect("dir");
        let managed = env(dir.path(), "");
        write(
            &managed
                .home
                .as_ref()
                .expect("home")
                .join(".anvil")
                .join("config.toml"),
            &config_with_endpoint("http://models.internal.example:443/v1"),
        );
        let error = unchecked_wiring(&managed, false)
            .err()
            .expect("refused under require_tls");
        assert!(format!("{error:#}").contains("require_tls"), "{error:#}");
    }

    #[test]
    fn run_is_refused_without_a_terminal_on_both_ends() {
        assert_eq!(run_refusal(true, true, None), None);
        assert_eq!(run_refusal(true, true, Some("xterm-256color")), None);
        for (stdin, stdout, term, word) in [
            (false, true, None, "standard input"),
            (true, false, None, "standard output"),
            (false, false, None, "standard input"),
            (true, true, Some("dumb"), "TERM=dumb"),
        ] {
            let reason = run_refusal(stdin, stdout, term).expect("refused");
            assert!(reason.contains(word), "{reason}");
            assert!(reason.contains("no session was started"), "{reason}");
        }
    }

    #[test]
    fn a_user_configuration_that_conflicts_with_the_policy_stops_the_session() {
        let dir = tempfile::tempdir().expect("dir");
        let env = env(dir.path(), "[models]\nproviders = [\"other\"]\n");
        let error = project_wiring(&env, false).err().expect("refused");
        assert!(
            format!("{error:#}").contains("[models] providers"),
            "{error:#}"
        );
    }
}
