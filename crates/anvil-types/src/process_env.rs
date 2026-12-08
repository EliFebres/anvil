//! The one place Anvil reads its own environment.
//!
//! Anvil is configured by the policy file, not by environment variables.
//! It reads the few variables in [`READ`], each for the stated reason, and
//! the one variable the policy's `[model] api_key_env` names. Every read
//! goes through [`read`]; `tests/env_reads.rs` fails when non-test code
//! reads the environment anywhere else. What a started program receives is
//! a separate, fixed list: [`crate::child_env`].

/// The variables Anvil reads by a fixed name, each with the reason.
pub const READ: &[(&str, &str)] = &[
    (
        "USERNAME",
        "names the user in each log record and in the log file name",
    ),
    ("COMPUTERNAME", "names the machine in each log record"),
    (
        "USERDOMAIN",
        "names the domain of the user's Windows account in the first log record",
    ),
    (
        "NO_COLOR",
        "when set to a value that is not empty, the UI draws without color",
    ),
];

/// The value of one environment variable.
///
/// # Arguments
///
/// * `name` - The variable: a name in [`READ`], or the one the policy's
///   `[model] api_key_env` names.
///
/// # Returns
///
/// The value, or `None` when the variable is not set or is not Unicode.
pub fn read(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Every variable of Anvil's environment, for the redactor, which removes
/// the values of variables whose name marks a secret from what the model
/// receives. Nothing else may use the whole environment.
///
/// # Returns
///
/// The name and value pairs that are Unicode.
pub fn all() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixed_names_are_few_and_none_configures_anvil() {
        let names: Vec<&str> = READ.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            ["USERNAME", "COMPUTERNAME", "USERDOMAIN", "NO_COLOR"]
        );
        for (name, reason) in READ {
            assert!(!reason.is_empty(), "{name} has a reason");
            assert!(!name.starts_with("ANVIL_"), "{name}");
        }
    }

    #[test]
    fn a_variable_that_is_not_set_reads_as_none() {
        assert_eq!(read("ANVIL_TEST_VARIABLE_THAT_IS_NEVER_SET"), None);
        assert!(all().iter().all(|(name, _)| !name.is_empty()));
    }
}
