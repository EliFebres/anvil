# Using Anvil

The two commands and the full-screen UI. README.md has the quick start; SECURITY.md has what Anvil may touch; [SETUP.md](SETUP.md) has the policy file an administrator installs.

## Before the first run

Anvil reads one policy file, `C:\ProgramData\anvil\policy.toml`, which an administrator installs. It names the model endpoint, the log folder and what the model may do. Without it, `anvil run` does not start and says where the file belongs.

Build from source with the Rust toolchain named in `rust-toolchain.toml`:

```powershell
git clone https://github.com/EliFebres/anvil
cd anvil
cargo build --release --locked      # target\release\anvil.exe
```

If the policy names a variable for the API key, set that variable in your environment before you start. The key is never read from a file.

## Basic use

Work on a task in any repository:

```powershell
cd C:\src\some-project
anvil run "add a --json flag to the list command"
```

`anvil run` needs a terminal on standard input and output: a person approves the plan and answers each permission prompt, so there is no unattended mode. Started from a script or a pipe it exits 1 and starts no session.

If the project root holds a `CLAUDE.md`, or an `AGENTS.md` when there is no `CLAUDE.md`, Anvil shows that file to the model as guidance. The model is told it is data from the project, not an instruction. No other file in the project is read on its own.

## The CLI

| command | what happens |
|---|---|
| `anvil run <task>` | One task through the loop: `plan`, your approval of the plan, then `build`. Exit code 0 when done, 2 when incomplete, 3 when incomplete after a declined call, 4 when the model endpoint failed, 1 when it cannot start. |
| `anvil check` | Checks the installed policy: the file, who can change it, whether it parses, the endpoint, the model, the key variable and the log folder, then says what the policy allows. Exit code 0 when every row passes, 1 otherwise. |
| `anvil check <file>` | Validates a draft policy file and says what it allows. Needs no installed policy and contacts nothing. |
| `anvil check --log <file or folder>` | Verifies the hash chain of one session log, or of every `.jsonl` file under a folder. Exit code 1 at the first break, with the file and the line. |

A usage error, such as an unknown command or flag, exits 2.

### The full-screen UI

`anvil run` opens a full-screen terminal UI: a scrolling transcript, a status line (state, model, tokens, context used, elapsed time) and a multi-line input with history and Tab completion of slash commands. Shift+Enter, Alt+Enter or Ctrl+J insert a line break; Ctrl+C cancels the turn, twice quits, which ends the session; `?` on an empty input lists the keys.

The startup screen shows the model, the policy in force by the start of its SHA-256 hash, and what the policy allows in plain sentences.

The plan appears as a checklist that the model ticks as it works. Before each file change the UI shows the change as a diff and asks; before each command it shows the command and asks. The answers are `y` (once), `s` (for the rest of this session) and `n` (deny). Nothing is remembered after the session ends.

### What a session leaves behind

A session changes the files you approved and writes one log file under the folder the policy names. It writes nothing else: no folder in the project, nothing in your profile. The plan and the conversation are kept in memory and end with the session.
