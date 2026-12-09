# Using Anvil

This document is for the developer who runs Anvil. An administrator installs the policy first; [SETUP.md](SETUP.md) covers that, and SECURITY.md covers what Anvil may touch.

## Starting a session

```powershell
$env:ANVIL_API_KEY = "..."      # only if the policy names a key variable; it names which one
az login                        # only if the policy says auth = "entra"; once, until the sign-in expires
anvil check                     # is this machine ready?
cd C:\src\some-project
anvil run                       # or: anvil run "add a --json flag to the list command"
```

`anvil run` opens a session in the current folder. It needs the installed policy and a terminal on standard input and output: a person sends each request and answers each question, so there is no unattended mode. Started from a script or a pipe it exits 1 and starts nothing.

With Entra sign-in Anvil asks the Azure CLI for a token when the session starts. When nobody is signed in, the session does not start and the message says to run `az login`.

The startup screen shows the policy in plain words: the addresses requests go to, the model or the two models, how file changes and commands are approved, the full path of this session's log, and the first 12 characters of the policy's SHA-256.

### Python virtual environments

Anvil starts a program only from a `PATH` folder outside the project (the row "Commands are limited" in [SECURITY.md](../SECURITY.md#why-it-is-safe)), so the Python inside a project's own `.venv` is not started. To run tests with the project's packages, create the virtual environment outside the project folder, activate it, and start `anvil run` from that terminal:

```powershell
python -m venv C:\venvs\myproject
C:\venvs\myproject\Scripts\Activate.ps1
cd C:\src\myproject
pip install -r requirements.txt
anvil run
```

`python` and `ruff` then resolve to that environment's programs.

## The plan and build loop

Every request you type is one task with the same steps. The status line always names the step and says whether the model can change anything.

| step | status line | what happens |
|---|---|---|
| Plan | `PLANNING · read-only` | The model reads the project. It ends with an answer, which ends the task, or with a plan: its steps, every file it will create, change or delete, by its real path from the project root, and every command it will run. A `CLAUDE.md` in the project root, or an `AGENTS.md` when there is none, is shown to the model as guidance, marked as data from the project. |
| Approve | `AWAITING APPROVAL · read-only` | You answer `y` (approve), `f` (send back with feedback: type it, then Enter) or `n` (reject). Nothing is built before `y`. |
| Build | `BUILDING · may change files` | The model carries out the plan and ticks its steps. When the policy allows the project's test command, the model runs it and fixes what failed, for at most three failed runs. |
| Finish | `WAITING · nothing runs` | Anvil shows the outcome, the files changed with lines added and removed, whether the tests ran and passed, the tools used, tokens and time. The session waits for the next request. |

## Approvals, what each answer covers, and `/undo`

Before a file change Anvil shows the change of that call as a diff; before a command it shows the exact command. When no diff can be computed, because the file is over 1 MiB or is not UTF-8 text, the prompt says so, says what the call does to the file and shows the content it would write. A prompt takes `y` and `t` once its end has been on screen: when the command or the diff is longer than the box, the lower edge of the box says `more below`, and PageDown, End or the wheel show the rest. A command with a tab, an invisible character or a long run of spaces is refused before anyone is asked.

| answer | covers |
|---|---|
| `y` | This one change or this one command. |
| `t` | This one file, or this exact command, until the task ends. Nothing wider can be approved. |
| `n` or Esc | Nothing. The model is told it was declined. Both answer at any time. Esc does not answer a plan. |

With `[approvals]` set to `plan` in the policy, a file or an exact command the approved plan named does not ask again; everything else does. Nothing is remembered after a task ends.

After each command, a cancelled one included, Anvil lists the files the command created, changed or deleted and whether the plan named them. The list leaves out ignored files, dependency and build output folders such as `target` and `node_modules`, and files over 8 MiB whose size and time did not change. If a command changed a secret file, a git directory, the policy file or the log folder, wherever it lies, the build stops and you answer `c` (continue the task) or `e` (end it).

When two tool calls in a row fail on one step, or the tests fail two runs in a row, the build pauses and shows the open step and the last failure. You answer `k` (the same model keeps going), `p` (the planner model works on this one step, then the first model goes on) or `s` (stop the task; Esc does the same). `p` is offered when the policy names a planner and an executor. No model changes without your answer.

A session has a token limit, set by the administrator in the policy. When the session reaches it, the running task ends, the screen says so, and the session closes after a key press. Start `anvil run` again to go on. `/undo` belongs to a session and is not available for the tasks of a session that closed.

`/undo` takes back what the last finished or cancelled task changed through the file tools: changed files get their earlier contents, created files are deleted, deleted files come back. Repeat it to step back through earlier tasks of the session. It asks before it overwrites a file that changed since, and it is not available while a task runs. Files a command changed are listed and stay as they are.

## Keys

| key | what it does |
|---|---|
| Enter | Send the request. On an empty input, open or close the selected tool call. |
| Shift+Enter, Alt+Enter, Ctrl+J | A new line in the input. |
| Ctrl+A, Ctrl+E | Start and end of the line in the input. |
| Up, Down | Earlier and later requests. |
| Tab | Complete a slash command: `/help`, `/undo`, `/expand`, `/quit` (`/exit` and `/q` do the same). |
| Ctrl+Up, Ctrl+Down | Select the previous or next tool call. A click on a tool call opens it. |
| Ctrl+L | Clear the view. The session keeps everything. |
| Ctrl+C | Close a prompt with its safe answer (no) and cancel the task, which ends a running command and every process it started. The command is still checked for what it changed and has its line in the log. Twice within two seconds ends the session. |
| paste | Pasted text of several characters with a line break is inserted into the input, line breaks included, and nothing is sent until you press Enter. While a prompt is open such a paste is dropped. Shorter pasted text, or text without a line break, arrives as typed keys. |
| `?` on an empty input, `/help` | The list of every key. |

## Scrolling and copying

- The UI takes the whole terminal window, so it scrolls the session itself: the mouse wheel, PageUp and PageDown scroll. Home goes to the first line of the session, End to the last. Home and End always scroll; Ctrl+A and Ctrl+E always move the cursor in the input.
- While you read earlier text, new output does not move the view. The last row then says `more below` with the number of new lines; End returns to the latest output and follows it again. Typing does the same.
- Inside a prompt, the wheel, the arrows, PageUp, PageDown, Home and End scroll the prompt's own content, such as a long diff.

The UI asks the terminal for the mouse so that the wheel reaches it. Dragging therefore does not select text by itself. There are two ways to copy:

- **Hold a key while dragging.** In Windows Terminal, hold Shift and drag, then copy with Ctrl+Shift+C, Enter or a right-click. In the VS Code terminal, hold Alt and drag (Shift on some versions), then copy with Ctrl+C. The classic console window has no such key.
- **F2, select mode.** F2 hands the mouse back to the terminal in every terminal, the classic console included, and the status line says `select mode: drag to select, F2 to return`. Select and copy the way the terminal does it. In select mode the wheel is the terminal's, and the Up and Down keys scroll the session. F2 again returns to scrolling with the wheel.

## Checking a machine and its logs

| command | what it does |
|---|---|
| `anvil check` | Checks the installed policy: one row each for the file, who can change it, whether it parses, the endpoint, the model, the key variable and the log folder. Each failed row has a `fix:` line. Then one `Result:` sentence, then what the policy allows in plain sentences. |
| `anvil check <file>` | Validates a draft policy and says what it allows. It needs no installed policy and contacts nothing. |
| `anvil check --log <file or folder>` | Verifies the hash chain of one session log, or of every `.jsonl` file under a folder, and names the file and line of the first break. A log whose file name does not carry the user and session of its lines fails too. |

Exit codes of `anvil check`: 0 when everything is in order, 1 when a check fails, a draft is not valid or a log is broken, and 2 for a command line Anvil does not understand. `anvil run` exits 0 when you leave the session and 1 when it cannot start or a line of its log cannot be written. A session changes the files you approved and writes one log file under the folder the policy names. [LOG_FORMAT.md](LOG_FORMAT.md) describes it. The conversation and what `/undo` needs are kept in memory and end with the session.
