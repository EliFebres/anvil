//! The ready-made command lists `anvil setup` offers.
//!
//! This is the one table. `policy.example.toml` holds the same lists, and
//! a test compares the two. No command here downloads or installs
//! packages by name; a test checks that as well.

/// The commands every ready-made list starts with: git, reading only.
pub const GIT_READ_ONLY: [&str; 4] = ["git status *", "git diff *", "git log *", "git show *"];

/// The test and lint commands of one language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language {
    /// The name the wizard and the example file show.
    pub name: &'static str,
    /// The command patterns ticking it adds.
    pub commands: &'static [&'static str],
}

/// The languages an administrator can tick, in the order shown.
pub const LANGUAGES: [Language; 4] = [
    Language {
        name: "Python",
        commands: &["python -m pytest *", "ruff check *"],
    },
    Language {
        name: "Rust",
        commands: &[
            "cargo test *",
            "cargo check *",
            "cargo clippy *",
            "cargo fmt --check *",
        ],
    },
    Language {
        name: "Node",
        commands: &["npm.cmd test *"],
    },
    Language {
        name: ".NET",
        commands: &["dotnet test *", "dotnet build *"],
    },
];

/// The allowlist for a choice of languages.
///
/// # Arguments
///
/// * `ticked` - Indexes into [`LANGUAGES`]; one that is out of range adds
///   nothing.
///
/// # Returns
///
/// Read-only git, then each ticked language's commands in table order.
pub fn allow_list(ticked: &[usize]) -> Vec<String> {
    let mut allow: Vec<String> = GIT_READ_ONLY.iter().map(|c| (*c).to_owned()).collect();
    for (index, language) in LANGUAGES.iter().enumerate() {
        if ticked.contains(&index) {
            allow.extend(language.commands.iter().map(|c| (*c).to_owned()));
        }
    }
    allow
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use anvil_types::shell::{CommandPattern, ShellMode, validate_shell};

    use super::*;

    /// The example file's `allow` list as (section, commands): the
    /// commands before the first comment line, then one section for each
    /// comment line, named by its first word. Commented-out commands count.
    fn example_sections() -> Vec<(String, Vec<String>)> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../policy.example.toml");
        let text = std::fs::read_to_string(path).expect("policy.example.toml is readable");
        let mut sections = vec![(String::new(), Vec::new())];
        let block = text
            .lines()
            .skip_while(|line| !line.starts_with("allow = ["))
            .skip(1)
            .take_while(|line| line.trim() != "]");
        for line in block {
            let line = line.trim().trim_start_matches('#').trim();
            match line
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix("\","))
            {
                Some(command) => {
                    let last = sections.last_mut().expect("a section");
                    last.1.push(command.to_owned());
                }
                None => {
                    let name = line.split([':', ' ']).next().unwrap_or_default();
                    sections.push((name.to_owned(), Vec::new()));
                }
            }
        }
        sections
    }

    #[test]
    fn the_wizard_s_lists_equal_the_example_file_s() {
        let mut expected = vec![(
            String::new(),
            GIT_READ_ONLY.iter().map(|c| (*c).to_owned()).collect(),
        )];
        for language in LANGUAGES {
            expected.push((
                language.name.to_owned(),
                language.commands.iter().map(|c| (*c).to_owned()).collect(),
            ));
        }
        assert_eq!(example_sections(), expected);
    }

    #[test]
    fn every_list_the_wizard_can_write_passes_the_policy_s_pattern_validation() {
        for mask in 0..16usize {
            let ticked: Vec<usize> = (0..4).filter(|bit| mask & (1 << bit) != 0).collect();
            let allow = allow_list(&ticked);
            validate_shell(ShellMode::Allowlist, &allow)
                .unwrap_or_else(|error| panic!("{ticked:?}: {error}"));
            let expected: usize = GIT_READ_ONLY.len()
                + ticked
                    .iter()
                    .map(|index| LANGUAGES[*index].commands.len())
                    .sum::<usize>();
            assert_eq!(allow.len(), expected, "{ticked:?}");
        }
        assert_eq!(allow_list(&[]), GIT_READ_ONLY);
        assert_eq!(allow_list(&[9]), GIT_READ_ONLY, "out of range adds nothing");
    }

    #[test]
    fn no_ready_made_command_downloads_or_installs_packages() {
        for command in allow_list(&[0, 1, 2, 3]) {
            let pattern = CommandPattern::parse(&command)
                .unwrap_or_else(|error| panic!("`{command}`: {error}"));
            assert_eq!(pattern.fetches_or_installs(), None, "`{command}`");
            let program = command.split(' ').next().unwrap_or_default();
            for runner in ["npx", "pnpx", "bunx", "uvx", "pipx", "pip", "winget"] {
                assert_ne!(program.trim_end_matches(".cmd"), runner, "`{command}`");
            }
            for word in ["install", "add", "restore", "update", "upgrade", "publish"] {
                assert!(
                    !command.split(' ').any(|part| part == word),
                    "`{command}` holds `{word}`"
                );
            }
        }
    }
}
