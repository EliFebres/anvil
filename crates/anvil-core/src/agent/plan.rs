//! The plan, parsed: its steps, the files it will create, change or delete,
//! and the commands it will run.
//!
//! The model writes a plan in one fixed markdown shape, which the Plan
//! prompt teaches:
//!
//! ```text
//! # Plan
//!
//! 1. [ ] First step
//! 2. [ ] Second step
//!
//! ## Files
//!
//! - change: src/lib.rs
//! - create: tests/new.rs
//!
//! ## Commands
//!
//! - `cargo test`
//! ```
//!
//! `None` stands for an empty list under `## Files` or `## Commands`. A
//! reply without a `# Plan` heading is not a plan but an answer. A plan
//! whose shape is wrong is not shown to anyone: [`Plan::parse`] says
//! exactly what is wrong, and the loop sends that back to the model.

use anvil_types::shell::split_command;

/// The heading that makes a reply a plan.
const PLAN_HEADING: &str = "# Plan";

/// The heading of the file list.
const FILES_HEADING: &str = "## Files";

/// The heading of the command list.
const COMMANDS_HEADING: &str = "## Commands";

/// What stands for an empty list.
const NONE: &str = "none";

/// What a plan will do to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAction {
    /// Make a file that does not exist.
    Create,
    /// Change a file that exists.
    Change,
    /// Delete a file.
    Delete,
}

impl FileAction {
    /// The word the plan uses.
    ///
    /// # Returns
    ///
    /// `create`, `change` or `delete`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Change => "change",
            Self::Delete => "delete",
        }
    }

    /// Reads the word of a file line.
    fn parse(word: &str) -> Option<Self> {
        [Self::Create, Self::Change, Self::Delete]
            .into_iter()
            .find(|action| word.eq_ignore_ascii_case(action.as_str()))
    }
}

/// One file the plan names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    /// What will happen to it.
    pub action: FileAction,
    /// The path as the plan wrote it.
    pub path: String,
}

/// One command the plan names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCommand {
    /// The command as the plan wrote it.
    pub text: String,
    /// Its words, the program first.
    pub argv: Vec<String>,
}

/// One numbered step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStep {
    /// The step's number, as written.
    pub number: u32,
    /// What the step does.
    pub text: String,
    /// Whether the model ticked it.
    pub done: bool,
}

/// A plan in the required shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The checklist, in order. Never empty.
    pub steps: Vec<PlanStep>,
    /// Every file the plan will create, change or delete.
    pub files: Vec<PlannedFile>,
    /// Every command the plan will run.
    pub commands: Vec<PlannedCommand>,
}

/// What ticking one step did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    /// The step was open and is now ticked.
    Ticked,
    /// The step was ticked already.
    AlreadyDone,
    /// The plan has no step with that number.
    NoSuchStep,
}

impl Plan {
    /// Reads a plan out of the model's reply.
    ///
    /// # Arguments
    ///
    /// * `reply` - The text the model ended its turn with.
    ///
    /// # Returns
    ///
    /// The plan, or `None` when the reply has no `# Plan` heading: it is
    /// an answer, and the task ends with it.
    ///
    /// # Errors
    ///
    /// One sentence for the model saying exactly what is wrong: no
    /// numbered `[ ]` step, a missing or empty `## Files` or `## Commands`
    /// section, a line in one of them that is not in the required form, or
    /// a command that is not one program with plain arguments.
    pub fn parse(reply: &str) -> Result<Option<Self>, String> {
        let mut lines = reply.lines().map(str::trim);
        if !lines.any(|line| line == PLAN_HEADING) {
            return Ok(None);
        }
        let mut steps = Vec::new();
        let mut files: Option<Vec<String>> = None;
        let mut commands: Option<Vec<String>> = None;
        for line in lines.filter(|line| !line.is_empty()) {
            if line.eq_ignore_ascii_case(FILES_HEADING) {
                files = Some(Vec::new());
            } else if line.eq_ignore_ascii_case(COMMANDS_HEADING) {
                commands = Some(Vec::new());
            } else if let Some(section) = &mut commands {
                section.push(line.to_owned());
            } else if let Some(section) = &mut files {
                section.push(line.to_owned());
            } else if let Some(step) = parse_step(line) {
                steps.push(step);
            }
        }
        if steps.is_empty() {
            return Err(format!(
                "the plan has no step; write each step under `{PLAN_HEADING}` as a numbered line with an open box, such as `1. [ ] Add the flag`"
            ));
        }
        let files = section_lines(files, FILES_HEADING, "- change: src/lib.rs")?
            .iter()
            .map(|line| parse_file(line))
            .collect::<Result<Vec<_>, _>>()?;
        let commands = section_lines(commands, COMMANDS_HEADING, "- `cargo test`")?
            .iter()
            .map(|line| parse_command(line))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(Self {
            steps,
            files,
            commands,
        }))
    }

    /// Ticks one step.
    ///
    /// # Arguments
    ///
    /// * `number` - The step's number, as written in the plan.
    ///
    /// # Returns
    ///
    /// What happened.
    pub fn tick(&mut self, number: u32) -> Tick {
        match self.steps.iter_mut().find(|step| step.number == number) {
            None => Tick::NoSuchStep,
            Some(step) if step.done => Tick::AlreadyDone,
            Some(step) => {
                step.done = true;
                Tick::Ticked
            }
        }
    }

    /// The paths of the planned files, as written.
    ///
    /// # Returns
    ///
    /// One entry per file line.
    pub fn file_paths(&self) -> Vec<String> {
        self.files.iter().map(|file| file.path.clone()).collect()
    }

    /// The plan in the shape it is written in, with the boxes as they stand.
    ///
    /// # Returns
    ///
    /// Markdown: the steps, then `## Files` and `## Commands`.
    pub fn to_markdown(&self) -> String {
        let mut text = format!("{PLAN_HEADING}\n\n");
        for step in &self.steps {
            let mark = if step.done { "x" } else { " " };
            text.push_str(&format!("{}. [{mark}] {}\n", step.number, step.text));
        }
        text.push_str(&format!("\n{FILES_HEADING}\n\n"));
        for file in &self.files {
            text.push_str(&format!("- {}: {}\n", file.action.as_str(), file.path));
        }
        if self.files.is_empty() {
            text.push_str("None\n");
        }
        text.push_str(&format!("\n{COMMANDS_HEADING}\n\n"));
        for command in &self.commands {
            text.push_str(&format!("- `{}`\n", command.text));
        }
        if self.commands.is_empty() {
            text.push_str("None\n");
        }
        text
    }
}

/// One `1. [ ] text` line; a line of any other form is not a step.
fn parse_step(line: &str) -> Option<PlanStep> {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let number = line[..digits].parse().ok()?;
    let rest = line[digits..].strip_prefix('.')?.trim_start();
    let (done, text) = if let Some(text) = rest.strip_prefix("[ ]") {
        (false, text)
    } else {
        let text = rest
            .strip_prefix("[x]")
            .or_else(|| rest.strip_prefix("[X]"))?;
        (true, text)
    };
    let text = text.trim();
    (!text.is_empty()).then(|| PlanStep {
        number,
        text: text.to_owned(),
        done,
    })
}

/// The lines of a section, without a `None` line.
///
/// # Errors
///
/// When the section is missing, or holds neither a line nor `None`.
fn section_lines(
    section: Option<Vec<String>>,
    heading: &str,
    example: &str,
) -> Result<Vec<String>, String> {
    let Some(lines) = section else {
        return Err(format!(
            "the plan has no `{heading}` section; add it after the steps, with one line such as `{example}` for each entry, or the single line `None`"
        ));
    };
    if lines.is_empty() {
        return Err(format!(
            "the `{heading}` section is empty; write one line such as `{example}` for each entry, or the single line `None`"
        ));
    }
    Ok(lines
        .into_iter()
        .filter(|line| !unlisted(line).eq_ignore_ascii_case(NONE))
        .collect())
}

/// A list line without its `- ` marker.
fn unlisted(line: &str) -> &str {
    line.strip_prefix(['-', '*']).unwrap_or(line).trim()
}

/// One `- change: path` line.
fn parse_file(line: &str) -> Result<PlannedFile, String> {
    let wrong = || {
        format!(
            "the line `{line}` under `{FILES_HEADING}` is not `- create: <path>`, `- change: <path>` or `- delete: <path>`"
        )
    };
    let (word, path) = unlisted(line).split_once(':').ok_or_else(wrong)?;
    let action = FileAction::parse(word.trim()).ok_or_else(wrong)?;
    let path = path.trim().trim_matches('`').trim();
    if path.is_empty() {
        return Err(wrong());
    }
    Ok(PlannedFile {
        action,
        path: path.to_owned(),
    })
}

/// One command line: the command between backticks.
fn parse_command(line: &str) -> Result<PlannedCommand, String> {
    let text = unlisted(line)
        .strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
        .map(str::trim)
        .filter(|text| !text.is_empty() && !text.contains('`'))
        .ok_or_else(|| {
            format!(
                "the line `{line}` under `{COMMANDS_HEADING}` is not one command between backticks, such as - `cargo test`"
            )
        })?;
    let argv = split_command(text).map_err(|reason| {
        format!("the command `{text}` under `{COMMANDS_HEADING}` cannot be used: {reason}")
    })?;
    Ok(PlannedCommand {
        text: text.to_owned(),
        argv,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "I looked at the code.\n\n# Plan\n\nAssumption: [ ] is not a step.\n\n1. [ ] Add the flag to `src/cli.rs`\n2. [x] Test it\n10. [ ] Tidy up\n   - a sub bullet\n\n## Files\n\n- change: src/cli.rs\n- create: `tests/flag.rs`\n- delete: old/unused.rs\n\n## Commands\n\n- `cargo test -p app`\n`git status`\n";

    fn parsed(text: &str) -> Plan {
        Plan::parse(text)
            .expect("the shape is right")
            .expect("a plan")
    }

    fn reason(text: &str) -> String {
        Plan::parse(text).expect_err("the shape is wrong")
    }

    #[test]
    fn a_plan_in_the_required_shape_parses_into_steps_files_and_commands() {
        let plan = parsed(PLAN);
        let steps: Vec<(u32, &str, bool)> = plan
            .steps
            .iter()
            .map(|step| (step.number, step.text.as_str(), step.done))
            .collect();
        assert_eq!(
            steps,
            [
                (1, "Add the flag to `src/cli.rs`", false),
                (2, "Test it", true),
                (10, "Tidy up", false)
            ]
        );
        let files: Vec<(FileAction, &str)> = plan
            .files
            .iter()
            .map(|file| (file.action, file.path.as_str()))
            .collect();
        assert_eq!(
            files,
            [
                (FileAction::Change, "src/cli.rs"),
                (FileAction::Create, "tests/flag.rs"),
                (FileAction::Delete, "old/unused.rs")
            ]
        );
        assert_eq!(plan.commands[0].text, "cargo test -p app");
        assert_eq!(plan.commands[0].argv, ["cargo", "test", "-p", "app"]);
        assert_eq!(plan.commands[1].argv, ["git", "status"]);
        assert_eq!(plan.file_paths().len(), 3);
    }

    #[test]
    fn a_reply_without_the_plan_heading_is_an_answer() {
        for answer in [
            "The function is in src/lib.rs.",
            "",
            "## Plan\n1. [ ] not the heading",
            "Here is my # Plan for you",
            "1. [ ] steps without a heading\n## Files\nNone\n## Commands\nNone",
        ] {
            assert_eq!(Plan::parse(answer), Ok(None), "{answer:?}");
        }
    }

    #[test]
    fn none_stands_for_an_empty_list_and_one_step_is_a_plan() {
        for text in [
            "# Plan\n1. [ ] Fix the typo\n## Files\n- change: README.md\n## Commands\nNone\n",
            "# Plan\n\n1. [ ] Fix the typo\n\n## files\n\n- change: README.md\n\n## COMMANDS\n\n- none\n",
        ] {
            let plan = parsed(text);
            assert_eq!(plan.steps.len(), 1);
            assert_eq!(plan.files.len(), 1);
            assert!(plan.commands.is_empty());
        }
        let nothing = parsed("# Plan\n1. [ ] Look\n## Files\nNone\n## Commands\nNone\n");
        assert!(nothing.files.is_empty() && nothing.commands.is_empty());
    }

    #[test]
    fn a_plan_in_the_wrong_shape_is_refused_with_the_exact_reason() {
        for (text, word) in [
            ("# Plan\n\nJust do it.\n", "has no step"),
            (
                "# Plan\n1. [ ] a\n## Commands\nNone\n",
                "has no `## Files` section",
            ),
            (
                "# Plan\n1. [ ] a\n## Files\nNone\n",
                "has no `## Commands` section",
            ),
            (
                "# Plan\n1. [ ] a\n## Files\n## Commands\nNone\n",
                "`## Files` section is empty",
            ),
            (
                "# Plan\n1. [ ] a\n## Files\n- src/lib.rs\n## Commands\nNone\n",
                "the line `- src/lib.rs` under `## Files`",
            ),
            (
                "# Plan\n1. [ ] a\n## Files\n- rename: a.rs\n## Commands\nNone\n",
                "the line `- rename: a.rs`",
            ),
            (
                "# Plan\n1. [ ] a\n## Files\n- change:\n## Commands\nNone\n",
                "under `## Files`",
            ),
            (
                "# Plan\n1. [ ] a\n## Files\nNone\n## Commands\n- cargo test\n",
                "is not one command between backticks",
            ),
            (
                "# Plan\n1. [ ] a\n## Files\nNone\n## Commands\n- `cargo test` then `git status`\n",
                "is not one command between backticks",
            ),
            (
                "# Plan\n1. [ ] a\n## Files\nNone\n## Commands\n- `cargo test && git push`\n",
                "shell metacharacter",
            ),
        ] {
            let reason = reason(text);
            assert!(reason.contains(word), "{text:?}: {reason}");
        }
    }

    #[test]
    fn tick_marks_one_numbered_step_and_the_markdown_shows_it() {
        let mut plan = parsed(PLAN);
        assert_eq!(plan.tick(1), Tick::Ticked);
        assert_eq!(plan.tick(1), Tick::AlreadyDone);
        assert_eq!(plan.tick(2), Tick::AlreadyDone);
        assert_eq!(plan.tick(3), Tick::NoSuchStep);
        assert_eq!(plan.tick(0), Tick::NoSuchStep);
        let text = plan.to_markdown();
        assert_eq!(
            text,
            "# Plan\n\n1. [x] Add the flag to `src/cli.rs`\n2. [x] Test it\n10. [ ] Tidy up\n\n## Files\n\n- change: src/cli.rs\n- create: tests/flag.rs\n- delete: old/unused.rs\n\n## Commands\n\n- `cargo test -p app`\n- `git status`\n"
        );
        assert_eq!(parsed(&text), plan, "the markdown parses back");
        let empty = parsed("# Plan\n1. [ ] a\n## Files\nNone\n## Commands\nNone\n");
        assert_eq!(
            empty.to_markdown(),
            "# Plan\n\n1. [ ] a\n\n## Files\n\nNone\n\n## Commands\n\nNone\n"
        );
    }
}
