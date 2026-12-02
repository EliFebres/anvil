//! The rules store: `~/.anvil/rules.toml`.
//!
//! A rule is one sentence the coder must follow, tagged with the languages
//! it applies to. The file is plain TOML with one `[[rules]]` table per rule, written in a
//! shape that is easy to edit by hand.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::MemoryError;
use crate::languages::is_detectable;

/// Longest allowed rule id, in characters.
pub const MAX_ID_LEN: usize = 64;

/// The language tag that matches every file.
pub const ANY_LANGUAGE: &str = "*";

/// The comment written at the top of a saved rules file.
const FILE_HEADER: &str = "\
# anvil standing rules. Edit by hand.
# Each rule has an id (kebab-case), the languages it applies to (a list, or
# [\"*\"] for all) and the rule itself (one sentence).

";

/// One standing rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Kebab-case identifier shown beside the rule.
    pub id: String,
    /// Languages the rule applies to, such as `python`, or `*` for all.
    pub languages: Vec<String>,
    /// The rule, one sentence.
    pub rule: String,
}

impl Rule {
    /// Checks the rule's fields.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the id is kebab-case and the text and language list
    /// are non-empty.
    ///
    /// # Errors
    ///
    /// The first [`MemoryError`] found.
    pub fn validate(&self) -> Result<(), MemoryError> {
        if !is_kebab_case(&self.id) {
            return Err(MemoryError::InvalidRuleId {
                id: self.id.clone(),
                max: MAX_ID_LEN,
            });
        }
        if self.rule.trim().is_empty() {
            return Err(MemoryError::EmptyRule {
                id: self.id.clone(),
            });
        }
        if self
            .languages
            .iter()
            .all(|language| language.trim().is_empty())
        {
            return Err(MemoryError::NoLanguages {
                id: self.id.clone(),
            });
        }
        Ok(())
    }

    /// Whether the rule belongs in a prompt for a project in these languages.
    ///
    /// A rule for a language no scan can detect is always kept: hiding it
    /// would silently drop a rule the owner wrote on purpose.
    ///
    /// # Arguments
    ///
    /// * `present` - The languages found in the project.
    ///
    /// # Returns
    ///
    /// `true` for `*`, for a listed language that is present and for a
    /// listed language that cannot be detected.
    pub fn is_relevant_to(&self, present: &BTreeSet<&str>) -> bool {
        self.languages.iter().any(|listed| {
            listed == ANY_LANGUAGE
                || !is_detectable(listed)
                || present
                    .iter()
                    .any(|found| found.eq_ignore_ascii_case(listed))
        })
    }

    /// The language list as shown in prompts: `python, rust` or `all languages`.
    fn languages_label(&self) -> String {
        if self
            .languages
            .iter()
            .any(|language| language == ANY_LANGUAGE)
        {
            return "all languages".to_owned();
        }
        self.languages.join(", ")
    }
}

/// Every standing rule, in file order.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleSet {
    /// The rules.
    #[serde(default)]
    pub rules: Vec<Rule>,
}

impl RuleSet {
    /// Reads and validates a rules file.
    ///
    /// # Arguments
    ///
    /// * `path` - The file.
    ///
    /// # Returns
    ///
    /// The rules.
    ///
    /// # Errors
    ///
    /// [`MemoryError::Io`] when the file cannot be read,
    /// [`MemoryError::RemovedCheck`] when a rule still sets `check`,
    /// [`MemoryError::Parse`] when it is not valid TOML, or a validation
    /// error naming the rule at fault.
    pub fn load(path: &Path) -> Result<Self, MemoryError> {
        let text = std::fs::read_to_string(path).map_err(|error| MemoryError::io(path, &error))?;
        if let Some(id) = rule_with_removed_check(&text) {
            return Err(MemoryError::RemovedCheck {
                path: path.to_path_buf(),
                id,
            });
        }
        let set: Self = toml::from_str(&text).map_err(|error| MemoryError::Parse {
            path: path.to_path_buf(),
            detail: error.to_string(),
        })?;
        set.validate()?;
        Ok(set)
    }

    /// Reads a rules file, writing the seed rules first when it is missing.
    ///
    /// # Arguments
    ///
    /// * `path` - The file.
    ///
    /// # Returns
    ///
    /// The rules and whether the file was just seeded.
    ///
    /// # Errors
    ///
    /// As [`RuleSet::load`], or [`MemoryError::Io`] when the seed cannot be written.
    pub fn open(path: &Path) -> Result<(Self, bool), MemoryError> {
        if path.is_file() {
            return Ok((Self::load(path)?, false));
        }
        let seed = Self::seed();
        seed.save(path)?;
        Ok((seed, true))
    }

    /// Writes the rules as TOML, creating the parent directory.
    ///
    /// # Arguments
    ///
    /// * `path` - The file.
    ///
    /// # Errors
    ///
    /// [`MemoryError::Io`] when the directory or file cannot be written.
    pub fn save(&self, path: &Path) -> Result<(), MemoryError> {
        debug_assert!(self.validate().is_ok(), "saving an invalid rule set");
        if let Some(parent) = path.parent() {
            anvil_types::private_fs::create_dir_all(parent)
                .map_err(|error| MemoryError::io(parent, &error))?;
        }
        anvil_types::private_fs::write(path, format!("{FILE_HEADER}{}", self.to_toml()))
            .map_err(|error| MemoryError::io(path, &error))
    }

    /// The rules as TOML, one `[[rules]]` table each.
    ///
    /// Written by hand rather than with serde so the file keeps one key
    /// per line in the order the header documents.
    ///
    /// # Returns
    ///
    /// The TOML text.
    pub fn to_toml(&self) -> String {
        let quote = |text: &str| toml::Value::String(text.to_owned()).to_string();
        let mut out = String::new();
        for rule in &self.rules {
            out.push_str(
                "[[rules]]
",
            );
            out.push_str(&format!(
                "id = {}
",
                quote(&rule.id)
            ));
            let languages = rule
                .languages
                .iter()
                .map(|language| quote(language))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "languages = [{languages}]
"
            ));
            out.push_str(&format!(
                "rule = {}
",
                quote(&rule.rule)
            ));
            out.push('\n');
        }
        out
    }

    /// Checks every rule and that ids are unique.
    ///
    /// # Returns
    ///
    /// `Ok(())` when every rule validates and no id repeats.
    ///
    /// # Errors
    ///
    /// The first [`MemoryError`] found, in file order.
    pub fn validate(&self) -> Result<(), MemoryError> {
        let mut seen = std::collections::BTreeSet::new();
        for rule in &self.rules {
            rule.validate()?;
            if !seen.insert(rule.id.as_str()) {
                return Err(MemoryError::DuplicateRule {
                    id: rule.id.clone(),
                });
            }
        }
        Ok(())
    }

    /// Whether there are no rules.
    ///
    /// # Returns
    ///
    /// `true` when empty.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The rules that matter in a project, in file order.
    ///
    /// # Arguments
    ///
    /// * `present` - The languages found in the project. When none were
    ///   found (an empty project) nothing is filtered, because the project
    ///   may take any language.
    ///
    /// # Returns
    ///
    /// A copy holding every rule that [`Rule::is_relevant_to`] the project.
    pub fn relevant_to(&self, present: &BTreeSet<&str>) -> RuleSet {
        if present.is_empty() {
            return self.clone();
        }
        RuleSet {
            rules: self
                .rules
                .iter()
                .filter(|rule| rule.is_relevant_to(present))
                .cloned()
                .collect(),
        }
    }

    /// The numbered list for the coder's system prompt.
    ///
    /// # Returns
    ///
    /// The section body, or `None` when there are no rules.
    pub fn prompt_section(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        Some(format!(
            "Apply these to every file you touch, on top of the project's own conventions.\n\n{}",
            self.numbered_list()
        ))
    }

    /// The rules as `1. [id] (languages) rule` lines.
    ///
    /// # Returns
    ///
    /// One line per rule, in file order; empty without rules.
    pub fn numbered_list(&self) -> String {
        self.rules
            .iter()
            .enumerate()
            .map(|(index, rule)| {
                format!(
                    "{}. [{}] ({}) {}",
                    index + 1,
                    rule.id,
                    rule.languages_label(),
                    rule.rule.trim()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The rules a fresh `rules.toml` starts with.
    ///
    /// # Returns
    ///
    /// Four rules.
    pub fn seed() -> Self {
        let any = || vec![ANY_LANGUAGE.to_owned()];
        Self {
            rules: vec![
                Rule {
                    id: "google-docstrings".to_owned(),
                    languages: vec!["python".to_owned(), "rust".to_owned()],
                    rule: "Every public function and class gets a Google-style docstring (Python) \
                           or a Google-shaped doc comment (Rust): a one-line summary, then Args, \
                           Returns and Raises or Errors where they apply."
                        .to_owned(),
                },
                Rule {
                    id: "assert-boundaries".to_owned(),
                    languages: any(),
                    rule: "Validate inputs at class and function boundaries with assertions and \
                           descriptive errors."
                        .to_owned(),
                },
                Rule {
                    id: "minimal-comments".to_owned(),
                    languages: any(),
                    rule: "Write no inline comment that restates the code; a comment explains \
                           why, never what."
                        .to_owned(),
                },
                Rule {
                    id: "readable-first".to_owned(),
                    languages: any(),
                    rule: "An intermediate programmer must be able to follow any function \
                           without opening another file: YAGNI, DRY, orthogonality."
                        .to_owned(),
                },
            ],
        }
    }
}

/// The id of the first rule in `text` that still has the `check` key earlier
/// versions read, so the file fails with the reason instead of a parse error.
fn rule_with_removed_check(text: &str) -> Option<String> {
    let table: toml::Table = toml::from_str(text).ok()?;
    table
        .get("rules")?
        .as_array()?
        .iter()
        .filter_map(toml::Value::as_table)
        .find(|rule| rule.contains_key("check"))
        .map(|rule| {
            rule.get("id")
                .and_then(toml::Value::as_str)
                .unwrap_or("(no id)")
                .to_owned()
        })
}

/// Whether an id is lowercase kebab-case within the length limit.
fn is_kebab_case(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_ID_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_validates_and_round_trips_through_toml() {
        let seed = RuleSet::seed();
        seed.validate().expect("seed validates");
        assert_eq!(seed.rules.len(), 4);
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("deep").join("rules.toml");
        seed.save(&path).expect("saves");
        let text = std::fs::read_to_string(&path).expect("written");
        assert!(text.starts_with("# anvil standing rules"), "{text}");
        assert!(text.contains("[[rules]]"), "{text}");
        assert!(!text.contains("check"), "{text}");
        assert_eq!(RuleSet::load(&path).expect("loads"), seed);
    }

    #[test]
    fn open_seeds_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rules.toml");
        let (first, seeded) = RuleSet::open(&path).expect("opens");
        assert!(seeded);
        assert_eq!(first, RuleSet::seed());
        let (second, seeded) = RuleSet::open(&path).expect("opens again");
        assert!(!seeded);
        assert_eq!(second, first);
    }

    #[test]
    fn hand_written_files_parse_and_unknown_keys_are_refused() {
        let text = "[[rules]]\nid = \"no-todo\"\nlanguages = [\"rust\"]\nrule = \"Leave no TODO.\"\n\n[[rules]]\nid = \"plain\"\nlanguages = [\"*\"]\nrule = \"Be plain.\"\n";
        let set: RuleSet = toml::from_str(text).expect("parses");
        let back = set.to_toml();
        assert!(back.contains("languages = [\"rust\"]"), "{back}");
        assert_eq!(toml::from_str::<RuleSet>(&back).expect("parses back"), set);
        assert!(toml::from_str::<RuleSet>("[[rules]]\nid = \"x\"\nbogus = 1\n").is_err());
    }

    #[test]
    fn a_rules_file_that_still_sets_a_check_fails_with_the_reason() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rules.toml");
        let text = "[[rules]]\nid = \"plain\"\nlanguages = [\"*\"]\nrule = \"Be plain.\"\n\n[[rules]]\nid = \"no-todo\"\nlanguages = [\"rust\"]\nrule = \"Leave no TODO.\"\ncheck = { regex = \"TODO\" }\n";
        std::fs::write(&path, text).expect("write");
        let error = RuleSet::load(&path).expect_err("the removed key is refused");
        assert_eq!(
            error,
            MemoryError::RemovedCheck {
                path: path.clone(),
                id: "no-todo".to_owned()
            }
        );
        assert!(
            error.to_string().contains("rule checks were removed"),
            "{error}"
        );
    }

    #[test]
    fn validation_names_the_fault() {
        let mut set = RuleSet::seed();
        set.rules[0].id = "Bad Id".to_owned();
        assert!(matches!(
            set.validate(),
            Err(MemoryError::InvalidRuleId { .. })
        ));
        let mut set = RuleSet::seed();
        set.rules[1].rule = "  ".to_owned();
        assert_eq!(
            set.validate(),
            Err(MemoryError::EmptyRule {
                id: "assert-boundaries".to_owned()
            })
        );
        let mut set = RuleSet::seed();
        set.rules[1].languages.clear();
        assert!(matches!(
            set.validate(),
            Err(MemoryError::NoLanguages { .. })
        ));
        let mut set = RuleSet::seed();
        set.rules[1].id = "readable-first".to_owned();
        assert_eq!(
            set.validate(),
            Err(MemoryError::DuplicateRule {
                id: "readable-first".to_owned()
            })
        );
    }

    #[test]
    fn prompt_sections_snapshot() {
        let seed = RuleSet::seed();
        insta::assert_snapshot!("prompt_section", seed.prompt_section().expect("section"));
        assert_eq!(RuleSet::default().prompt_section(), None);
    }

    fn rule_for(id: &str, languages: &[&str]) -> Rule {
        Rule {
            id: id.to_owned(),
            languages: languages.iter().map(|tag| (*tag).to_owned()).collect(),
            rule: format!("Rule {id}."),
        }
    }

    #[test]
    fn rules_are_filtered_by_project_language() {
        let set = RuleSet {
            rules: vec![
                rule_for("py-only", &["python"]),
                rule_for("any", &["*"]),
                rule_for("both", &["Python", "rust"]),
                rule_for("cobol-only", &["cobol"]),
            ],
        };
        let ids = |present: &[&str]| -> Vec<String> {
            set.relevant_to(&present.iter().copied().collect())
                .rules
                .into_iter()
                .map(|rule| rule.id)
                .collect()
        };
        assert_eq!(ids(&["rust"]), vec!["any", "both", "cobol-only"]);
        assert_eq!(
            ids(&["python"]),
            vec!["py-only", "any", "both", "cobol-only"]
        );
        assert_eq!(ids(&[]), vec!["py-only", "any", "both", "cobol-only"]);
    }

    #[test]
    fn nothing_filtered_means_identical_sections() {
        let seed = RuleSet::seed();
        let present: BTreeSet<&str> = ["python", "rust"].into_iter().collect();
        let kept = seed.relevant_to(&present);
        assert_eq!(kept, seed);
        assert_eq!(kept.prompt_section(), seed.prompt_section());
    }
}
