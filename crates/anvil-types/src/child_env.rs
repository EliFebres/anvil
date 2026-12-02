//! The environment anvil gives every program it starts: `shell` tool
//! commands and anvil's own git calls.
//!
//! Those programs do not inherit anvil's environment. They get a fixed
//! list of variables: the search path, the user's folders, the temp
//! folders, what Windows needs to start a program, and the Rust
//! toolchain's folders. Everything else stays out, in particular the API
//! key the policy's `api_key_env` names and any token in the user's own
//! environment. Nothing adds a name to the list, and no value of the
//! parent passes outside it: the `shell` tool sets one fixed variable of
//! its own (`PYTHONDONTWRITEBYTECODE=1`), and anvil's helper programs
//! (`whoami`, `icacls`, the ownership check) get `SystemRoot` only.

use std::ffi::OsString;

/// Variables every child gets when they are set.
pub const BASE_VARS: &[&str] = &[
    // Finding programs.
    "PATH",
    "PATHEXT",
    // What Windows programs need to start and find their own files.
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "SYSTEMDRIVE",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "PROCESSOR_IDENTIFIER",
    "OS",
    // The user's folders.
    "USERPROFILE",
    "USERNAME",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    // Temporary files.
    "TEMP",
    "TMP",
    // Terminal.
    "TERM",
    "NO_COLOR",
    // The Rust toolchain installed by rustup.
    "CARGO_HOME",
    "RUSTUP_HOME",
];

/// Words that mark a variable as a secret.
pub const SECRET_WORDS: &[&str] = &["TOKEN", "KEY", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"];

/// Whether a variable name looks like it holds a secret.
///
/// # Arguments
///
/// * `name` - The variable name.
///
/// # Returns
///
/// `true` when the upper-cased name contains one of [`SECRET_WORDS`].
pub fn looks_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    SECRET_WORDS.iter().any(|word| upper.contains(word))
}

/// Whether a child receives a variable.
///
/// Names compare without regard to case, because Windows treats `Path` and
/// `PATH` as one variable.
///
/// # Arguments
///
/// * `name` - The variable name.
///
/// # Returns
///
/// `true` for a name in [`BASE_VARS`].
pub fn may_pass(name: &str) -> bool {
    BASE_VARS.contains(&name.to_ascii_uppercase().as_str())
}

/// The variables of anvil's own environment a child may receive.
///
/// Call `env_clear()` on the command and then `envs(vars())`.
///
/// # Returns
///
/// The name and value pairs.
pub fn vars() -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(name, _)| name.to_str().is_some_and(may_pass))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_list_passes_and_keys_do_not() {
        for name in [
            "PATH",
            "Path",
            "TEMP",
            "SystemRoot",
            "USERPROFILE",
            "CARGO_HOME",
        ] {
            assert!(may_pass(name), "{name}");
        }
        for name in [
            "OPENAI_API_KEY",
            "ANVIL_API_KEY",
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "DB_PASSWORD",
            "HTTPS_PROXY",
            "HOME",
            "SHELL",
            "LC_ALL",
            "XDG_CONFIG_HOME",
            "PSMODULEPATH",
            "JAVA_HOME",
        ] {
            assert!(!may_pass(name), "{name}");
        }
    }

    #[test]
    fn no_base_name_looks_secret() {
        for name in BASE_VARS {
            assert!(!looks_secret(name), "{name}");
            assert_eq!(*name, name.to_ascii_uppercase(), "{name} is upper case");
        }
    }
}
