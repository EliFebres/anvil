# Security

This page is for the IT security team deciding whether Anvil may run on its machines. It answers three questions: what Anvil does, why that is safe, and what it cannot protect against.

Every control below is enforced in code and proven by a test that CI runs. The identifiers (`NET-1`, `FS-3`, ...) point to [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md), which names the test behind each claim. Anvil holds no certification and has had no independent security assessment.

## What Anvil does

Anvil is one Windows program on a developer's workstation. It lets a language model read, edit and test the code in one project folder.

- It does not run a model. It sends requests to a model endpoint the organization operates and to no other address.
- It works in one loop for every request: the model reads and writes a plan, a person approves it, the model builds. A person also answers before each file change and each command, unless the policy lets an approved plan cover what it named.
- `/undo` takes back what the last task changed through Anvil's file tools. It is the person's action; the model cannot call it.
- It has no server, no account, no background process, no self-update and no usage reporting.
- It does only what one policy file, installed by an administrator, allows. Without that file no session starts. `anvil setup` helps the administrator write and install that file.
- It writes a tamper-evident log of every session, in the folder the policy names.

## Why it is safe

Anvil assumes the model can be wrong or manipulated, and that a cloned repository can be hostile. So it does not rely on the model behaving. Each limit below is enforced by Anvil itself, outside the model's control.

| control | what it guarantees | proof |
|---|---|---|
| One network destination | Every request Anvil sends goes through one HTTP client that checks the address before connecting. Only the `host:port` of the model endpoint the policy names is reachable, over TLS except for an endpoint on the same machine. Redirects are never followed. `anvil setup`, before a policy exists, asks only the endpoint the administrator typed. | `NET-1`, `NET-2`, `NET-3`, `NET-7`, `SETUP-1` |
| Keys stay put | The API key is sent only to the endpoint it belongs to. Its value is redacted wherever it appears, whatever its length, and a server's error text is redacted before it is kept. It comes from one environment variable the policy names, never a file. `anvil setup` never asks for it, prints it or stores it. | `NET-4`, `KEY-1`, `KEY-2`, `SETUP-1` |
| Clean child processes | Every program Anvil starts begins from a cleared environment and gets a short fixed list of variables, so a command the model runs sees no key or token. A build-time scan fails if any code starts a program without clearing its environment. | `KEY-4` |
| Few environment variables | Anvil reads the key variable, `USERNAME`, `COMPUTERNAME` and `NO_COLOR` in one module that a build-time scan guards, and `PATH` to find an allowed program. None changes what the model may do. | `ENV-1`, `ENV-2` |
| File boundary | File tools open only paths inside the project. A network, device or other-drive path is refused by its spelling, before Windows is asked anything about it, so no path makes Windows contact another machine. Every other path is resolved the way Windows resolves it, so junctions, symbolic links, `..`, letter case, 8.3 short names, reserved device names, trailing dots and spaces, and alternate data streams cannot step outside. | `FS-1`, `FS-2`, `FS-9`, `FS-10`, `FS-12`, `FS-13` |
| Secret files | Key and credential files are refused even inside the project, and searches skip them: `.env`, private keys and certificates, key stores, SSH and cloud credential folders, `.git/config`, browser profiles. The policy can add more, by name or by folder. | `FS-3`, `FS-14` |
| Protected files | File tools never write inside `.git`, and never write or delete the policy file or anything in the log folder. They never read, write or delete a secret file. | `FS-3`, `FS-4`, `FS-5` |
| Exact edits | An edit changes only the text it matched. Every other byte, the line endings and a byte order mark stay as they were. | `FS-8` |
| Plan first | Every request starts with a plan. While the plan is written, the tools that change a file or run a command do not exist for the model: they are not offered, and a call to one cannot execute. A plan lists every file and every command it will touch, and nothing is built until a person approves it. No flag, environment variable, repository file or policy value approves a plan. `anvil run` refuses to start without a terminal. | `POL-9`, `PERM-7`, `PERM-9` |
| A person approves | With `[approvals]` set to `each`, the default, every file change and every command asks a person first. With `plan`, a file or an exact command the approved plan named does not ask again, and anything else does. A person may approve one file or one exact command for the rest of the task; nothing wider, and nothing is kept after the task. | `PERM-3`, `PERM-6`, `PERM-8` |
| Commands are limited | Commands are off unless the policy lists them. A command runs only when its first words are exactly the words of a listed pattern, and a pattern must spell out the subcommand of a package manager, build tool or interpreter. Shells, script hosts, installers and network clients cannot be listed. The program is found on `PATH` outside the project and started as an argument list in the project root, so there are no pipes, redirects or chained commands. A batch file runs through `cmd.exe`, so it starts only when the policy names it and with no argument `cmd.exe` would read. A time limit and an output cap apply, and at the limit or when the turn is cancelled the program and every process it started are ended. | `SH-1`, `SH-2`, `SH-4`, `SH-8`, `SH-9`, `SH-13` |
| Arguments are checked | No word on a command line may name a path outside the project, a secret or denied file, a response file or a variable to expand, in any of the spellings the tests list. git runs only listed subcommands, none of which contacts a remote, and takes no option that writes a file or starts a program. | `SH-3`, `SH-4`, `SH-7`, `SH-14` |
| Check after each command | After a command ends, Anvil compares the project's files with what they were before it and reports each file the command created, changed or deleted, and whether the plan named it. A change to a secret or denied file, a git directory, the policy file or the log folder stops the task; nothing else runs until a person decides to continue or end it. | `SH-10`, `SH-11` |
| Undo | `/undo` restores what a task changed through the file tools, byte for byte, and asks before it overwrites a file changed since. Changes a command made are listed, not restored. Each undo is a line in the log. | `UNDO-1`, `UNDO-2`, `UNDO-3`, `UNDO-4` |
| Redaction | Known secret shapes are removed from everything the model receives and from every text in the log, before it is written: API keys, GitHub, GitLab, Slack and Stripe tokens, private key blocks, the password in a URL, secret environment values, and patterns the policy adds. UTF-16 text is read in its decoded form. Redaction cannot be turned off. | `RED-1`, `RED-2`, `RED-3`, `RED-5`, `LOG-12` |
| Untrusted data is marked | File contents, command output and the repository's instruction file reach the model inside delimiters carrying a random value the content cannot know, with instructions to treat them as data. | `RED-6`, `RED-8` |
| Administrator policy | One file at `C:\ProgramData\anvil\policy.toml` sets the limits. Its path is fixed in the binary. The policy is required: Anvil refuses to start if the file is missing, if anyone but an administrator can change it, or if it does not parse or has an unknown key. `anvil check <file>` refuses everything a session would refuse. Nothing a user or repository sets can change it. `anvil setup` installs it only from an elevated terminal and never replaces a policy without showing the differences and asking. | `POL-1`, `POL-2`, `POL-3`, `POL-4`, `POL-11`, `SETUP-2`, `SETUP-3` |
| Hostile repositories | Nothing in a cloned repository changes what Anvil does. It cannot add a network destination, a key, an allowed command or an approval, and Anvil runs nothing it ships. Its instruction file (`CLAUDE.md` or `AGENTS.md`) is read as untrusted data, and only when it is a plain file in the project root that the file tools may read. | `REPO-1`, `REPO-2`, `RED-8` |
| Tamper-evident log | Each session writes one log file, a line for each event as it happens. Every line carries the hash of the one before, so an edited, removed or reordered line is detected, and `anvil check --log` names the file and the line. When a line cannot be written, the session stops at once: no model request and no tool call follows. Anvil never deletes, rotates or rewrites a log. | `LOG-1`, `LOG-2`, `LOG-5`, `LOG-6`, `LOG-7` |
| Release integrity | Releases are built only from a version tag with locked dependencies. The release workflow writes checksums and a software bill of materials and attests build provenance. Every workflow action is pinned to a commit. `cargo deny` fails CI on a dependency with a known advisory; it is a CI check, not a test. | `SUP-1`, `SUP-2`, `SUP-3`, `SUP-4` |

## What Anvil cannot do

These limits are real. Plan around them.

- **It does not sandbox the programs it starts.** An allowed program runs with the user's own rights. Anvil controls which program starts and with which arguments, not what that program then does: it could read or write files outside the project or use the network, and Anvil would not see changes outside the project. `cargo test`, `npm.cmd test` and `dotnet build` download the dependencies a project declares. The protections are the approved plan, the approval of each command, the allowlist, the check after each command inside the project, and the log. Real confinement on Windows needs an operating-system sandbox: a job object with a restricted or app-container token that can write only to the project and has no network. That takes a small amount of `unsafe` Windows API code, which this codebase forbids today. Where the present limit is unacceptable, turn commands off in the policy, or run Anvil inside a virtual machine the organization provides.
- **It has had no independent assessment.** The tests in docs/SECURITY_TESTS.md are Anvil's own. Nobody outside the project has reviewed or tested this version.
- **The model can write files that other tools later run or trust.** With a person's approval the file tools write any file in the project except the ones named above: a CI workflow, a build script, a test file, `package.json` scripts, a `justfile`, editor settings, `.gitattributes`, and `CLAUDE.md`, which Anvil shows to the model as guidance in the next session. A test file is code, and an allowed test command runs it. Review the diff like any other change before it is run or merged.
- **An argument check cannot see what a program reads by itself.** Anvil checks the words on the command line. A program's own configuration files and environment decide what else it opens, and a file inside the project can name another one.
- **It does not keep data from the model endpoint.** Everything a session reads is sent there. Redaction catches known key shapes. It does not catch a password in a configuration file, a connection string that is not a URL with a password, a token of a vendor not listed above, or customer data.
- **It does not prevent prompt injection.** Marking content as data lowers the risk; a model can still follow instructions it reads. The approvals, the file boundary and the command limits are what bound the damage.
- **One tool call can run without its log line.** A tool call's line is written when the call ends. If that write fails, the call has already run; the session then stops and nothing else runs.
- **A short paste can answer a prompt.** Pasted text of several characters with a line break is recognised and dropped while a prompt is open. Pasted text without a line break, or a single letter with one, is not told apart from typing.
- **It does not detect hard links.** The secret and protected file checks look at names. A hard link from an ordinary name to a secret file would be read as ordinary. Creating one takes an approved command.
- **It does not undo what a command changed.** `/undo` restores the changes of the file tools. A file a command changed is reported and listed, and stays as the command left it.
- **It may leave a detached process running.** When a command is stopped, the processes it started are found through it. One whose parent had already exited by itself is not found.
- **It cannot prove its own log was not cut short or rewritten whole** by someone who can write the file: the hashes use no key, so that person can recompute them. Put the log folder where users can add files but not change or delete them, and collect the logs from there.
- **It does not verify who the user is.** The user and machine names in the log come from the environment, which the user controls. There is no single sign-on.
- **It does not bind a local administrator.** Someone with administrator rights can replace the policy file. The policy limits users without those rights.
- **It does not set permissions on its logs.** Log files inherit the access list of the log folder, which the administrator sets; docs/SETUP.md has the commands. The only access list Anvil sets is that of the policy file and its folder, when an administrator installs the policy with `anvil setup`.
- **It does not store the key in a credential store.** The key lives in one environment variable.
- **Its binaries are not code-signed** with a publisher certificate. Checksums and build provenance stand in for that.

## Who is responsible for what

| party | responsible for |
|---|---|
| Anvil | What the model may read, change, run and send on the workstation, enforcing the policy, and the log. |
| The model host | The model server: patching, access, and what it keeps of the prompts it receives. Treat everything a session reads as sent there. |
| The organization | Who may run Anvil and with which policy, the network around it, the Windows account it runs under, collecting the logs, and reviewing changes before they merge. |

## What leaves the machine and what is stored

**Sent by Anvil:** requests to the model endpoint, and nothing else. They carry the task, the repository's instruction file, the files and command output the tools read, and the conversation so far, after redaction. A program the policy allows can use the network by itself, and when the policy puts the log folder on a network share, the log goes to that server.

**Stored by a session:** one thing, the session log. `anvil setup`, which an administrator runs, writes one more file, the policy, where the administrator asks for it, and creates the log folder when the administrator agrees. `anvil check` and `anvil setup` create the log folder when it does not exist and test it by adding a file that removes itself.

| what | where |
|---|---|
| Session log, hash-chained. It holds, in full after redaction, each request, each plan, the arguments of every tool call (which include the text written to files) and the first 2,000 characters of each command's output, with every decision, file digest and token count. | The folder the policy names, one file for each session. This is the one path Anvil writes outside the project, and it may be a network share. |

The log folder therefore holds source code. Protect it as the source is protected: limit who can read it. Redaction removes known secret shapes from the log, not everything that is confidential. How long logs are kept is the organization's decision; Anvil has no setting for it. [docs/LOG_FORMAT.md](docs/LOG_FORMAT.md) describes every line.

Anvil writes nothing else: nothing into the project folder besides the changes a person approved, and nothing into the user's profile. The conversation and what `/undo` needs are kept in memory and are gone when the session ends; of the conversation, the log keeps what is listed above.

Nothing stored is uploaded. There is no upload code.

## Reporting a vulnerability

Report privately through GitHub: on the repository's **Security** tab choose **Report a vulnerability**. This opens an advisory only the maintainers can see. Do not open a public issue for a vulnerability.

Include the version (`anvil --version`) and the steps that show the problem.
