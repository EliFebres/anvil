# Security

This page is for the IT security team deciding whether Anvil may run on its machines. It answers three questions: what Anvil does, why that is safe, and what it cannot protect against.

Every control below is enforced in code and proven by a test that CI runs. The identifiers (`NET-1`, `FS-3`, ...) point to [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md), which names the test behind each claim. Anvil holds no certification and has had no independent security assessment.

## What Anvil does

Anvil is one Windows program on a developer's workstation. It lets a language model read, edit and test the code in one project folder.

- It does not run a model. It sends requests to a model endpoint the organization operates and to no other address.
- It works in one loop for every request: the model reads and writes a plan, a person approves it, the model builds. A person also answers before each file change and each command, unless the policy lets an approved plan cover what it named.
- `/undo` takes back what the last task changed through Anvil's file tools. It is the person's action; the model cannot call it.
- It has no server, no account, no background process, no self-update and no usage reporting.
- It does only what one policy file, installed by an administrator, allows. Without that file it does not start.
- It writes a tamper-evident log of every session on the local machine.

## Why it is safe

Anvil assumes the model can be wrong or manipulated, and that a cloned repository can be hostile. So it does not rely on the model behaving. Each limit below is enforced by Anvil itself, outside the model's control.

| control | what it guarantees | proof |
|---|---|---|
| One network destination | Every request goes through one HTTP client that checks the address before connecting. Only the `host:port` of the model endpoint the policy names is reachable, over TLS except for an endpoint on the same machine. Redirects are never followed. | `NET-1`, `NET-2`, `NET-3`, `NET-7` |
| Keys stay put | The API key is sent only to the endpoint it belongs to, and is redacted if a server echoes it back. It comes from one environment variable the policy names, never a file. | `NET-4`, `KEY-1`, `KEY-2` |
| Clean child processes | Every program Anvil starts gets a cleared environment with no keys or tokens in it. A build-time scan fails if any code starts a program another way. | `KEY-4` |
| File boundary | File tools open only paths inside the project. Paths are resolved the way Windows resolves them, so junctions, symbolic links, `..`, other drives, UNC and device paths, letter case, 8.3 short names, reserved device names, trailing dots and spaces, and alternate data streams cannot step outside. | `FS-1`, `FS-2`, `FS-9`, `FS-10`, `FS-12` |
| Secret files | Key and credential files are refused even inside the project, and searches skip them: `.env`, private keys and certificates, key stores, SSH and cloud credential folders, `.git/config`, browser profiles. The policy can add more. | `FS-3` |
| Protected files | File tools never write inside `.git`, never write the policy file and never write anything in the log folder. | `FS-4`, `FS-5` |
| Exact edits | An edit changes only the text it matched. Every other byte, the line endings and a byte order mark stay as they were. | `FS-8` |
| Plan first | Every request starts with a plan. While the plan is written, the tools that change a file or run a command do not exist for the model: they are not offered, and a call to one cannot execute. A plan lists every file and every command it will touch, and nothing is built until a person approves it. No flag, environment variable, repository file or policy value approves a plan. Anvil refuses to start without a terminal. | `POL-9`, `PERM-7`, `PERM-9` |
| A person approves | With `[approvals]` set to `each`, the default, every file change and every command asks a person first. With `plan`, a file or an exact command the approved plan named does not ask again, and anything else does. A person may approve one file or one exact command for the rest of the task; nothing wider, and nothing is kept after the task. | `PERM-3`, `PERM-6`, `PERM-8` |
| Commands are limited | Commands are off unless the policy lists them. A listed program is started directly with no shell, in the project root, so there are no pipes, redirects or chained commands. No argument may name a path outside the project. A program that fetches from the network or installs software runs only when the policy names it. A time limit and an output cap apply, and at the limit or when the turn is cancelled the program and every process it started are ended. | `SH-1`, `SH-2`, `SH-3`, `SH-4`, `SH-8`, `SH-9` |
| Check after each command | After a command ends, Anvil compares the project's files with what they were before it and reports each file the command created, changed or deleted, and whether the plan named it. A change to a secret file, a git directory, the policy file or the log folder stops the task; nothing else runs until a person decides to continue or end it. | `SH-10`, `SH-11` |
| Undo | `/undo` restores what a task changed through the file tools, byte for byte, and asks before it overwrites a file changed since. Changes a command made are listed, not restored. | `UNDO-1`, `UNDO-2`, `UNDO-3` |
| Redaction | Known secret shapes are removed from everything the model receives: API keys, tokens, private key blocks, secret environment values, and patterns the policy adds. Redaction cannot be turned off. | `RED-1`, `RED-2`, `RED-3`, `RED-5` |
| Untrusted data is marked | File contents, command output and the repository's instruction file reach the model inside delimiters carrying a random value the content cannot know, with instructions to treat them as data. | `RED-6`, `RED-8` |
| Administrator policy | One file at `C:\ProgramData\anvil\policy.toml` sets the limits. Its path is fixed in the binary. The policy is required: Anvil refuses to start if the file is missing, if anyone but an administrator can change it, or if it does not parse or has an unknown key. Nothing a user or repository sets can change it. | `POL-1`, `POL-2`, `POL-3`, `POL-4` |
| Hostile repositories | Nothing in a cloned repository changes what Anvil does. It cannot add a network destination, a key, an allowed command or an approval, and Anvil runs nothing it ships. Its instruction file (`CLAUDE.md` or `AGENTS.md`) is read as untrusted data. | `REPO-1`, `REPO-2`, `RED-8` |
| Tamper-evident log | Each session writes a log in which every record carries the hash of the one before, so an edited, removed or reordered record is detected. When the log cannot be written, the session stops. | `AUD-1`, `AUD-2`, `AUD-5`, `AUD-6` |
| Release integrity | Releases are built only from a version tag with locked dependencies, and ship with checksums, a software bill of materials and signed build provenance. Every workflow action is pinned to a commit. Dependencies with a known advisory fail the build. | `SUP-1`, `SUP-2`, `SUP-3`, `SUP-4` |

## What Anvil cannot do

These limits are real. Plan around them.

- **It does not sandbox the programs it starts.** An allowed program runs with the user's own rights. A test file is code, and the model can write it. Anvil controls which program starts and with which arguments, not what that program then does: it could read or write files outside the project or use the network, and Anvil would not see changes outside the project. The protections are the approved plan, the approval of each command, the allowlist, the check after each command inside the project, and the log. Real confinement on Windows needs an operating-system sandbox: a job object with a restricted or app-container token that can write only to the project and has no network. That takes a small amount of `unsafe` Windows API code, which this codebase forbids today. It would add that a started program cannot touch anything outside the project or open a connection, whatever it tries. Where the present limit is unacceptable, turn commands off in the policy, or run Anvil inside a virtual machine the organization provides.
- **It does not keep data from the model endpoint.** Everything a session reads is sent there. Redaction catches known key shapes. It does not catch a password in a configuration file, a connection string, or customer data.
- **It does not prevent prompt injection.** Marking content as data lowers the risk; a model can still follow instructions it reads. The approvals, the file boundary and the command limits are what bound the damage.
- **It does not detect hard links.** The secret and protected file checks look at names. A hard link from an ordinary name to a secret file would be read as ordinary. Creating one takes an approved command.
- **It does not undo what a command changed.** `/undo` restores the changes of the file tools. A file a command changed is reported and listed, and stays as the command left it.
- **It may leave a detached process running.** When a command is stopped, the processes it started are found through it. One whose parent had already exited by itself is not found.
- **It cannot prove its own log was not cut short or rewritten whole** by someone who can write the file. Put the log folder where users can add files but not change them, and collect the logs from there.
- **It does not verify who the user is.** The user and machine names in the log come from the environment. There is no single sign-on.
- **It does not set file permissions.** Its log files inherit the access list of the log folder.
- **It does not store the key in a credential store.** The key lives in one environment variable.
- **Its binaries are not code-signed** with a publisher certificate. Checksums and build provenance stand in for that.

## Who is responsible for what

| party | responsible for |
|---|---|
| Anvil | What the model may read, change, run and send on the workstation, enforcing the policy, and the log. |
| The model host | The model server: patching, access, and what it keeps of the prompts it receives. Treat everything a session reads as sent there. |
| The organization | Who may run Anvil and with which policy, the network around it, the Windows account it runs under, collecting the logs, and reviewing changes before they merge. |

## What leaves the machine and what is stored

**Leaves the machine:** requests to the model endpoint, and nothing else. They carry the task, the repository's instruction file, the files and command output the tools read, and the conversation so far, after redaction.

**Stored on the machine:** one thing, the session log.

| what | where |
|---|---|
| Session log, hash-chained, holding sizes and digests but no text | The folder the policy names, one file for each session |

Anvil writes nothing else: nothing into the project folder besides the changes a person approved, and nothing into the user's profile. The plan, the conversation and what `/undo` needs are kept in memory and are gone when the session ends.

Nothing stored is uploaded. There is no upload code.

## Reporting a vulnerability

Report privately through GitHub: on the repository's **Security** tab choose **Report a vulnerability**. This opens an advisory only the maintainers can see. Do not open a public issue for a vulnerability.

Include the version (`anvil --version`) and the steps that show the problem.
