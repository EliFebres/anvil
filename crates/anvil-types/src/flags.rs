//! Flags an allowlisted command may not carry.
//!
//! Security rule: a pattern in `[shell] allow` approves a program and its
//! first words, and a final `*` leaves the rest to the model. A flag that
//! makes an interpreter run code written on the command line (`python
//! -c`, `node -e`) would turn that rest into any program at all, so such
//! a flag is refused when the command is checked, before a person is
//! asked. An administrator adjusts this for one program with
//! `[[shell.rules]]`: more flags to refuse, or a built-in refusal lifted.
//!
//! This is a check of the words on a command line. It is not a sandbox:
//! a test runner or a build tool still runs the project's own code with
//! the user's rights.

use serde::{Deserialize, Serialize};

use crate::shell::{PYTHON_PROGRAMS, REFUSED_PROGRAMS, program_name};

/// Flags that make a program run code given on the command line, by
/// [`program_name`]. `cmd`, `powershell` and the other command
/// interpreters are not here because no pattern may name them at all
/// ([`REFUSED_PROGRAMS`]).
pub const INLINE_CODE_FLAGS: &[(&str, &[&str])] = &[
    ("python", &["-c"]),
    ("py", &["-c"]),
    ("pypy", &["-c"]),
    ("node", &["-e", "--eval", "-p", "--print"]),
    ("bun", &["-e", "--eval", "-p", "--print"]),
    ("deno", &["eval"]),
    ("perl", &["-e", "-E"]),
    ("ruby", &["-e"]),
    ("php", &["-r"]),
    ("lua", &["-e"]),
    ("rscript", &["-e"]),
    // GNU make reads the text as makefile lines, which can name commands.
    ("make", &["--eval"]),
    // `cmake -E env <program>` starts any program.
    ("cmake", &["-E"]),
];

/// Programs that read an option wherever it stands on the command line.
/// An interpreter stops at its script: `node build.js -p 8080` hands
/// `-p` to the script, not to node.
const OPTIONS_ANYWHERE: &[&str] = &["make", "cmake"];

/// One `[[shell.rules]]` entry: the flag rules of one program.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ShellRule {
    /// The program, as a pattern names it: `node`, `pytest`.
    pub program: String,
    /// Flags this program may never carry, on top of the built-in ones.
    pub refuse_flags: Vec<String>,
    /// Built-in inline-code flags this program may carry after all.
    pub allow_flags: Vec<String>,
}

/// The built-in inline-code flags of a program.
fn inline_code_flags(name: &str) -> &'static [&'static str] {
    INLINE_CODE_FLAGS
        .iter()
        .find(|(program, _)| *program == name)
        .map_or(&[], |(_, flags)| *flags)
}

/// Checks the `[[shell.rules]]` of a policy.
///
/// # Arguments
///
/// * `rules` - The entries.
///
/// # Errors
///
/// A message naming the entry that is wrong: no program, a program named
/// by a path or twice, a program Anvil never starts, a flag that does not
/// start with `-`, or an `allow_flags` entry that is not a built-in
/// refusal of that program, since nothing else can be lifted.
pub fn validate_rules(rules: &[ShellRule]) -> Result<(), String> {
    let mut seen = Vec::new();
    for rule in rules {
        let program = rule.program.trim();
        if program.is_empty() || program.contains(['/', '\\', ' ', '*']) {
            return Err(format!(
                "[[shell.rules]] program = \"{}\" must be one program name, such as \"node\"",
                rule.program
            ));
        }
        let name = program_name(program);
        if REFUSED_PROGRAMS.contains(&name.as_str()) {
            return Err(format!(
                "[[shell.rules]] names `{program}`, which Anvil never starts; remove the entry"
            ));
        }
        if seen.contains(&name) {
            return Err(format!(
                "[[shell.rules]] has two entries for `{program}`; write one"
            ));
        }
        for flag in &rule.refuse_flags {
            if !flag.starts_with('-') || flag.len() < 2 || flag.contains(char::is_whitespace) {
                return Err(format!(
                    "[[shell.rules]] for `{program}`: refuse_flags holds `{flag}`, which is not a flag; write it as the program takes it, such as \"--inspect\""
                ));
            }
        }
        let built_in = inline_code_flags(&name);
        for flag in &rule.allow_flags {
            if !built_in.contains(&flag.as_str()) {
                return Err(format!(
                    "[[shell.rules]] for `{program}`: allow_flags holds `{flag}`, but it can only lift a flag Anvil refuses for `{program}` by itself ({}). Path, secret and git rules cannot be lifted",
                    if built_in.is_empty() {
                        "there is none".to_owned()
                    } else {
                        built_in.join(", ")
                    }
                ));
            }
        }
        seen.push(name);
    }
    Ok(())
}

/// Whether the argument `arg` is the flag `flag`, in any way a program
/// reads it: the flag itself, with a value attached (`--eval=x`, `-cx`),
/// or as one letter of a bundle of short flags (`-Bc`, `-pe`).
fn is_flag(arg: &str, flag: &str) -> bool {
    if arg == flag {
        return true;
    }
    if !flag.starts_with('-') {
        return false;
    }
    if flag.starts_with("--") || flag.len() > 2 {
        return arg
            .strip_prefix(flag)
            .is_some_and(|rest| rest.starts_with('='));
    }
    if arg.starts_with(flag) {
        return true;
    }
    let letter = &flag[1..];
    arg.strip_prefix('-').is_some_and(|bundle| {
        !bundle.starts_with('-')
            && bundle.chars().all(|c| c.is_ascii_alphabetic())
            && bundle.contains(letter)
    })
}

/// Why a command's flags are refused, if they are.
///
/// The built-in flags of [`INLINE_CODE_FLAGS`] are looked for among the
/// arguments the program itself reads. For `make` and `cmake` that is
/// every argument. An interpreter reads options only before its script,
/// so when the first argument is the script or subcommand, as every
/// pattern of a policy requires, only that word is looked at (`deno
/// eval`); when options come first, every argument is. For Python the
/// arguments end at `-m <module>`: what follows belongs to the module
/// (`python -m pytest -c pytest.ini` names a configuration file). A flag
/// `refuse_flags` lists is looked for in every argument.
///
/// # Arguments
///
/// * `argv` - The split command, program first.
/// * `rules` - The policy's `[[shell.rules]]`.
///
/// # Returns
///
/// The reason, for the model, or `None` when the flags may run.
pub fn flag_refusal(argv: &[String], rules: &[ShellRule]) -> Option<String> {
    let (program, args) = argv.split_first()?;
    let name = program_name(program);
    let rule = rules
        .iter()
        .find(|rule| program_name(rule.program.trim()) == name);
    let before_module = if PYTHON_PROGRAMS.contains(&name.as_str()) {
        let module_at = args.iter().position(|arg| arg == "-m");
        &args[..module_at.unwrap_or(args.len())]
    } else {
        args
    };
    let script_first = before_module
        .first()
        .is_some_and(|first| !first.starts_with('-'));
    let own_args = if script_first && !OPTIONS_ANYWHERE.contains(&name.as_str()) {
        &before_module[..1]
    } else {
        before_module
    };
    for flag in inline_code_flags(&name) {
        let lifted =
            rule.is_some_and(|rule| rule.allow_flags.iter().any(|allowed| allowed == flag));
        if lifted {
            continue;
        }
        if let Some(arg) = own_args.iter().find(|arg| is_flag(arg, flag)) {
            return Some(format!(
                "`{arg}` is refused: `{flag}` makes {name} run code written on the command line instead of a file of the project. Write the code to a file with write_file and run that, if a pattern in the policy's [shell] allow covers it"
            ));
        }
    }
    let rule = rule?;
    rule.refuse_flags.iter().find_map(|flag| {
        let arg = args.iter().find(|arg| is_flag(arg, flag))?;
        Some(format!(
            "`{arg}` is refused: the policy's [[shell.rules]] refuses `{flag}` for {name}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(command: &str) -> Vec<String> {
        command.split(' ').map(str::to_owned).collect()
    }

    fn rule(program: &str, refuse: &[&str], allow: &[&str]) -> ShellRule {
        ShellRule {
            program: program.to_owned(),
            refuse_flags: refuse.iter().map(|flag| (*flag).to_owned()).collect(),
            allow_flags: allow.iter().map(|flag| (*flag).to_owned()).collect(),
        }
    }

    #[test]
    fn inline_code_is_refused_in_every_spelling() {
        for command in [
            "python -c import_os",
            "python3.12 -c import_os",
            "py -3 -c import_os",
            "python -Bc import_os",
            "python -cimport_os",
            "python.exe -B -c import_os",
            "node -e require('fs')",
            "node --eval=1",
            "node --test --eval 1",
            "node -pe 1",
            "node --print 1",
            "node.exe --require ./hook.js -e 1",
            "bun -e 1",
            "deno eval 1",
            "perl -ne print",
            "perl -E say",
            "ruby -e puts",
            "php -r phpinfo();",
            "lua -e print(1)",
            "Rscript -e q()",
            "make --eval=x:;calc",
            "make check --eval=x:;calc",
            "cmake -E env calc",
            "cmake --build build -E env calc",
        ] {
            let reason = flag_refusal(&argv(command), &[]);
            assert!(
                reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("run code written on the command line")),
                "{command}: {reason:?}"
            );
        }
    }

    #[test]
    fn ordinary_flags_and_a_module_s_own_flags_pass() {
        for command in [
            "python -m pytest -c pytest.ini -x",
            "python -B scripts/build.py",
            "node --test tests",
            "node build.js --env production",
            // After the script, a flag is the script's own.
            "node build.js -p 8080 -e staging",
            "python scripts/build.py -c release",
            "deno test eval",
            "pytest -c pytest.ini",
            "cargo test -p anvil-core -- --exact",
            "make -j4 check",
            "cmake --build build",
            "ruby -w script.rb",
            "git commit -m message",
        ] {
            assert_eq!(flag_refusal(&argv(command), &[]), None, "{command}");
        }
    }

    #[test]
    fn a_rule_adds_refusals_for_its_program_only() {
        let rules = [rule("node", &["--inspect", "-r"], &[])];
        for command in [
            "node --inspect build.js",
            "node --inspect=0.0.0.0:9229 build.js",
            "node -r ./hook.js build.js",
            "node.exe build.js --inspect",
        ] {
            let reason = flag_refusal(&argv(command), &rules).expect(command);
            assert!(reason.contains("[[shell.rules]] refuses"), "{reason}");
        }
        assert_eq!(flag_refusal(&argv("deno --inspect x.ts"), &rules), None);
        assert_eq!(flag_refusal(&argv("node --inspect-brk x.js"), &rules), None);
        // The built-in refusals stay.
        assert!(flag_refusal(&argv("node -e 1"), &rules).is_some());
    }

    #[test]
    fn a_rule_lifts_one_built_in_flag_for_one_program() {
        let rules = [rule("node", &[], &["-p"])];
        assert_eq!(flag_refusal(&argv("node -p 1"), &rules), None);
        assert!(flag_refusal(&argv("node -e 1"), &rules).is_some());
        assert!(flag_refusal(&argv("node --print 1"), &rules).is_some());
        assert!(flag_refusal(&argv("bun -p 1"), &rules).is_some());
    }

    #[test]
    fn rules_that_cannot_work_are_refused_when_the_policy_is_read() {
        let refused = |rule: ShellRule, part: &str| {
            let error = validate_rules(&[rule]).expect_err(part);
            assert!(error.contains(part), "{error}");
        };
        refused(rule("", &[], &[]), "one program name");
        refused(rule("tools/node", &[], &[]), "one program name");
        refused(rule("node *", &[], &[]), "one program name");
        refused(rule("powershell", &[], &["-Command"]), "never starts");
        refused(rule("cmd", &["/c"], &[]), "never starts");
        refused(rule("node", &["inspect"], &[]), "not a flag");
        refused(rule("node", &["-"], &[]), "not a flag");
        // Only a built-in inline-code refusal can be lifted.
        refused(rule("git", &[], &["--git-dir"]), "there is none");
        refused(rule("node", &[], &["--inspect"]), "can only lift");
        refused(rule("python", &[], &["-e"]), "can only lift");
        let twice = validate_rules(&[rule("node", &[], &[]), rule("node.exe", &[], &[])])
            .expect_err("twice");
        assert!(twice.contains("two entries"), "{twice}");
        assert_eq!(
            validate_rules(&[
                rule("node", &["--inspect"], &["-p"]),
                rule("pytest", &["-p"], &[])
            ]),
            Ok(())
        );
    }
}
