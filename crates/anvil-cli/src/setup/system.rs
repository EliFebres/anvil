//! What `anvil setup` does to the machine it runs on: the real [`World`].
//!
//! Windows' own tools are started by their full literal paths from a
//! cleared environment, the way the ownership check starts PowerShell, so
//! a user's `PATH` cannot stand in another program.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anvil_core::provider::Egress;
use anvil_core::provider::models::list_models;
use anvil_types::policy::{ModelPolicy, ToolCalls, ownership};

use super::{Probed, World};

/// Windows' tool that prints the groups of the current token.
const WHOAMI: &str = r"C:\Windows\System32\whoami.exe";

/// Windows' tool that sets owners and access lists.
const ICACLS: &str = r"C:\Windows\System32\icacls.exe";

/// The Administrators group, as `icacls` takes a security identifier.
const ADMINISTRATORS: &str = "*S-1-5-32-544";

/// The mandatory integrity levels of an elevated and of a system token.
const ELEVATED_LEVELS: [&str; 2] = ["S-1-16-12288", "S-1-16-16384"];

/// Wall clock for one model list request.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// The longest reason shown for a failed probe, in characters.
const REASON_LIMIT: usize = 300;

/// The machine `anvil setup` runs on.
pub struct System {
    /// Runs the one HTTP request the wizard makes.
    runtime: tokio::runtime::Runtime,
    /// Reads an environment variable; tests pass their own.
    env: fn(&str) -> Option<String>,
}

impl System {
    /// The real machine.
    ///
    /// # Arguments
    ///
    /// * `runtime` - The async runtime the model list request runs on.
    ///
    /// # Returns
    ///
    /// The machine, reading the process's own environment.
    pub fn new(runtime: tokio::runtime::Runtime) -> Self {
        Self {
            runtime,
            env: anvil_types::process_env::read,
        }
    }

    /// The machine with another source of environment variables.
    #[cfg(test)]
    pub fn with_env(runtime: tokio::runtime::Runtime, env: fn(&str) -> Option<String>) -> Self {
        Self { runtime, env }
    }

    /// The key in a variable, when it is set to something.
    fn key(&self, env: &str) -> Option<String> {
        (self.env)(env).filter(|value| !value.trim().is_empty())
    }
}

impl World for System {
    fn key_is_set(&self, env: &str) -> bool {
        self.key(env).is_some()
    }

    fn probe(&mut self, endpoint: &str, key_env: Option<&str>) -> Result<Probed, String> {
        let key = key_env.and_then(|env| self.key(env));
        let given = endpoint.trim_end_matches('/').to_owned();
        let mut candidates = vec![given.clone()];
        if !given.ends_with("/v1") {
            candidates.push(format!("{given}/v1"));
        }
        let mut failures = Vec::new();
        for base in candidates {
            // The egress allows exactly the address being asked about.
            let egress = Egress::from_model(&ModelPolicy {
                endpoint: base.clone(),
                name: String::new(),
                context_window: 1,
                api_key_env: None,
                ca_bundle: None,
                client_cert: None,
                client_key: None,
                proxy: None,
                tool_calls: ToolCalls::Native,
            })
            .map_err(|error| one_line(&error.to_string(), key.as_deref()))?;
            let listed =
                self.runtime
                    .block_on(list_models(&base, key.as_deref(), &egress, PROBE_TIMEOUT));
            match listed {
                Ok(models) => {
                    return Ok(Probed {
                        endpoint: base,
                        models,
                    });
                }
                Err(error) => failures.push(format!("{base}/models: {error}")),
            }
        }
        Err(one_line(&failures.join("; "), key.as_deref()))
    }

    fn test_log_folder(&mut self, dir: &Path) -> Result<(), String> {
        anvil_types::private_fs::create_dir_all(dir)
            .and_then(|()| {
                anvil_types::private_fs::probe(
                    dir,
                    &format!("anvil-setup-{}.tmp", std::process::id()),
                )
            })
            .map_err(|error| error.to_string())
    }

    fn is_elevated(&mut self) -> bool {
        Command::new(WHOAMI)
            .env_clear()
            .env("SystemRoot", r"C:\Windows")
            .arg("/groups")
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && groups_show_elevation(&String::from_utf8_lossy(&output.stdout))
            })
    }

    fn install(&mut self, path: &Path, text: &str) -> Result<(), String> {
        let dir = path
            .parent()
            .ok_or_else(|| format!("{} has no parent folder", path.display()))?;
        anvil_types::private_fs::create_dir_all(dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        anvil_types::private_fs::write(path, text)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        protect(dir, path)?;
        ownership::check(path)
    }
}

/// Whether the output of `whoami /groups` shows an elevated token: the
/// high or the system mandatory level. Security identifiers do not change
/// with the system language; the group names beside them do.
///
/// # Arguments
///
/// * `groups` - What `whoami /groups` printed.
///
/// # Returns
///
/// `true` for an elevated or system token.
pub fn groups_show_elevation(groups: &str) -> bool {
    groups
        .split_whitespace()
        .any(|word| ELEVATED_LEVELS.contains(&word))
}

/// The `icacls` runs that make a policy folder and file changeable by
/// administrators only, as argument lists. The installer runs exactly
/// these, and the printed install commands are these with the program
/// name in front.
///
/// The owner is set first. Without the right to do that nothing else is
/// changed, so a run that is not elevated leaves the folder as it was.
///
/// # Arguments
///
/// * `dir` - The policy folder.
/// * `file` - The policy file.
///
/// # Returns
///
/// Six argument lists: the owner of the folder and of the file; a reset of
/// each, which drops every entry someone added to it by hand; then the
/// access list of each with inheritance off: full control for
/// Administrators and SYSTEM, read and execute for Users.
pub fn icacls_steps(dir: &Path, file: &Path) -> Vec<Vec<String>> {
    let dir = dir.display().to_string();
    let file = file.display().to_string();
    let owner = |target: &str| {
        vec![
            target.to_owned(),
            "/setowner".to_owned(),
            ADMINISTRATORS.to_owned(),
        ]
    };
    // `/grant:r` replaces only the entries of the names it is given, so an
    // entry added for anyone else would survive without the reset.
    let reset = |target: &str| vec![target.to_owned(), "/reset".to_owned()];
    let grant = |target: &str, inherit: &str| {
        vec![
            target.to_owned(),
            "/inheritance:r".to_owned(),
            "/grant:r".to_owned(),
            format!("{ADMINISTRATORS}:{inherit}F"),
            format!("*S-1-5-18:{inherit}F"),
            format!("*S-1-5-32-545:{inherit}RX"),
        ]
    };
    vec![
        owner(&dir),
        owner(&file),
        reset(&dir),
        reset(&file),
        grant(&dir, "(OI)(CI)"),
        grant(&file, ""),
    ]
}

/// Runs [`icacls_steps`] and stops at the first that fails.
///
/// # Arguments
///
/// * `dir` - The policy folder.
/// * `file` - The policy file.
///
/// # Errors
///
/// A sentence naming the step that failed and what `icacls` said.
pub fn protect(dir: &Path, file: &Path) -> Result<(), String> {
    for step in icacls_steps(dir, file) {
        let output = Command::new(ICACLS)
            .env_clear()
            .env("SystemRoot", r"C:\Windows")
            .args(&step)
            .output()
            .map_err(|error| format!("cannot run {ICACLS}: {error}"))?;
        if !output.status.success() {
            let said = format!(
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Err(format!(
                "`icacls {}` failed: {}",
                step.join(" "),
                one_line(&said, None)
            ));
        }
    }
    Ok(())
}

/// Text as one line of bounded length, with the key taken out should a
/// server or a library have echoed it.
fn one_line(text: &str, key: Option<&str>) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = match key {
        Some(key) if !key.is_empty() => flat.replace(key, "[redacted]"),
        _ => flat,
    };
    if flat.chars().count() <= REASON_LIMIT {
        return flat;
    }
    let cut: String = flat.chars().take(REASON_LIMIT).collect();
    format!("{cut}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elevation_is_read_from_the_mandatory_level_identifier() {
        let medium = "Mandatory Label\\Medium Mandatory Level  Label  S-1-16-8192\r\nBUILTIN\\Administrators  Alias  S-1-5-32-544  Group used for deny only\r\n";
        assert!(!groups_show_elevation(medium));
        let high = "BUILTIN\\Administrators  Alias  S-1-5-32-544  Enabled group, Group owner\r\nMandatory Label\\High Mandatory Level  Label  S-1-16-12288\r\n";
        assert!(groups_show_elevation(high));
        assert!(groups_show_elevation(
            "Mandatory Label\\System Mandatory Level Label S-1-16-16384"
        ));
        assert!(!groups_show_elevation(""));
        assert!(
            !groups_show_elevation("S-1-16-122880"),
            "a longer identifier is another one"
        );
    }

    #[test]
    fn the_access_list_steps_set_the_owner_first_and_turn_inheritance_off() {
        let steps = icacls_steps(
            Path::new(r"C:\ProgramData\anvil"),
            Path::new(r"C:\ProgramData\anvil\policy.toml"),
        );
        let lines: Vec<String> = steps.iter().map(|step| step.join(" ")).collect();
        assert_eq!(
            lines,
            [
                r"C:\ProgramData\anvil /setowner *S-1-5-32-544",
                r"C:\ProgramData\anvil\policy.toml /setowner *S-1-5-32-544",
                r"C:\ProgramData\anvil /reset",
                r"C:\ProgramData\anvil\policy.toml /reset",
                r"C:\ProgramData\anvil /inheritance:r /grant:r *S-1-5-32-544:(OI)(CI)F *S-1-5-18:(OI)(CI)F *S-1-5-32-545:(OI)(CI)RX",
                r"C:\ProgramData\anvil\policy.toml /inheritance:r /grant:r *S-1-5-32-544:F *S-1-5-18:F *S-1-5-32-545:RX",
            ]
        );
    }

    /// The real tools on a folder of the test's own. Elevated, as on a CI
    /// runner, the result must satisfy the ownership check Anvil runs at
    /// start. Not elevated, the first step is refused and nothing changes.
    #[test]
    fn an_installed_policy_passes_the_ownership_check_when_elevated() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut system = System::new(runtime);
        let dir = tempfile::tempdir().expect("dir");
        let folder = dir.path().join("anvil");
        let path = folder.join("policy.toml");
        let installed = system.install(&path, "version = 2\n");
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file is written"),
            "version = 2\n"
        );
        if system.is_elevated() {
            assert_eq!(installed, Ok(()), "elevated: the ownership check passes");
            assert_eq!(ownership::check(&path), Ok(()));
        } else {
            let error = installed.expect_err("not elevated: the owner cannot be set");
            assert!(error.contains("/setowner"), "{error}");
            assert!(
                ownership::check(&path).is_err(),
                "a file this user owns stays refused"
            );
            std::fs::write(&path, "still writable\n")
                .expect("the access list was not changed, so the folder can be cleaned up");
        }
    }

    #[test]
    fn a_reason_is_one_bounded_line_without_the_key() {
        let reason = one_line("a\r\n  b\tsk-secret-1 c", Some("sk-secret-1"));
        assert_eq!(reason, "a b [redacted] c");
        let long = one_line(&"x".repeat(1000), None);
        assert_eq!(long.chars().count(), REASON_LIMIT + 3);
    }

    #[test]
    fn a_log_folder_is_created_and_takes_a_file_and_a_file_in_its_place_does_not() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut system = System::new(runtime);
        let dir = tempfile::tempdir().expect("dir");
        let logs = dir.path().join("a").join("logs");
        assert_eq!(system.test_log_folder(&logs), Ok(()));
        assert_eq!(std::fs::read_dir(&logs).expect("list").count(), 0);
        std::fs::write(dir.path().join("file"), "x").expect("write");
        assert!(system.test_log_folder(&dir.path().join("file")).is_err());
    }
}
