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

If the policy names a variable for the API key, set that variable in your environment before you start. The key is never read from a file. Besides it, Anvil reads `USERNAME` and `COMPUTERNAME` (they label the log), `NO_COLOR` (the UI draws without color) and `PATH` (to find an allowed program); [SETUP.md](SETUP.md) has the list. No variable changes what the model may do.

## Basic use

Open a session in any repository and type a request, or give the first request on the command line:

```powershell
cd C:\src\some-project
anvil run
anvil run "add a --json flag to the list command"
```

Every request is one task with the same steps:

1. **Plan.** The model can only read. It ends with an answer, which ends the task, or with a plan that lists its steps, every file it will create, change or delete, and every command it will run.
2. **Approve.** You see the plan and approve it, send it back with feedback, or reject it.
3. **Build.** The model carries out the plan. Each file change and each command asks you first; with `[approvals]` set to `plan` in the policy, a file or an exact command the plan named does not ask again.
4. **Check.** When the policy allows the project's test command, the model runs it and fixes what failed, for at most three failed runs.
5. **Finish.** Anvil shows what happened: the outcome, the files changed with lines added and removed, whether the tests ran and passed, the tools used, tokens and time. The session then waits for your next request.

`anvil run` needs a terminal on standard input and output: a person sends each request, approves its plan and answers each permission prompt, so there is no unattended mode. Started from a script or a pipe it exits 1 and starts no session.

If the project root holds a `CLAUDE.md`, or an `AGENTS.md` when there is no `CLAUDE.md`, Anvil shows that file to the model as guidance, unless it is a link or a file the file tools refuse to read. The model is told it is data from the project, not an instruction. No other file in the project is read on its own.

## The CLI

| command | what happens |
|---|---|
| `anvil run [request]` | Opens a session. Each request you send is one task: a plan, your approval of the plan, then the build. Exit code 0 when you leave the session, 1 when it cannot start or a line of its log cannot be written. |
| `anvil check` | Checks the installed policy: the file, who can change it, whether it parses, the endpoint, the model, the key variable and the log folder, then says what the policy allows. Exit code 0 when every row passes, 1 otherwise. |
| `anvil check <file>` | Validates a draft policy file and says what it allows. Needs no installed policy and contacts nothing. |
| `anvil check --log <file or folder>` | Verifies the hash chain of one session log, or of every `.jsonl` file under a folder. Exit code 1 at the first break, with the file, the line and what is wrong. Needs no installed policy. |

A usage error, such as an unknown command or flag, exits 2.

### The full-screen UI

`anvil run` opens a full-screen terminal UI: a scrolling transcript, a status line (the step, model, tokens, context used, elapsed time) and a multi-line input with history and Tab completion of slash commands. The step is `WAITING`, `PLANNING`, `AWAITING APPROVAL` or `BUILDING`, so it is always plain whether the model can change anything: only while it is building. Free text in the input is a request; the slash commands are `/help`, `/undo`, `/expand` and `/quit`. Shift+Enter, Alt+Enter or Ctrl+J insert a line break. Ctrl+C cancels the running task, which ends any running command with every process it started, and returns to waiting; twice within two seconds it quits, which ends the session. `?` on an empty input lists the keys.

The startup screen shows the model, the policy in force by the start of its SHA-256 hash, and what the policy allows in plain sentences.

The plan appears with its files and commands, and you answer `y` (approve), `f` (send back with feedback) or `n` (reject). Its steps are ticked as the model works. Before a file change the UI shows the change as a diff and asks; before a command it shows the exact command and asks. The answers are `y` (yes), `t` (yes, and this one file or this exact command for the rest of this task) and `n` (no). Nothing wider can be approved, and nothing is remembered after the task ends.

After each command the UI lists the files the command created, changed or deleted, and whether the plan named them. If a command changed a secret file, a git directory, the policy file or the log folder, the build stops and you decide: `c` continues the task, `e` ends it.

`/undo` takes back what the last finished or cancelled task changed through the file tools: changed files get their earlier contents back, created files are deleted, deleted files come back. Repeat it to step back through earlier tasks of the session. It asks before it overwrites a file that changed after the task ended. Files a command changed are listed and stay as they are. `/undo` is not available while a task runs.

### What a session leaves behind

A session changes the files you approved and writes one log file under the folder the policy names, a line for each thing that happened: your requests, the plans and your answers, every tool call with its arguments, every file change and the end of each task. [LOG_FORMAT.md](LOG_FORMAT.md) describes it. It writes nothing else: no folder in the project, nothing in your profile. The conversation and what `/undo` needs are kept in memory and end with the session.
