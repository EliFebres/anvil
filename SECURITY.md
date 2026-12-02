# Security

This page is for the IT security team deciding whether Anvil may run on its machines. It answers three questions: what Anvil does, why that is safe, and what it cannot protect against.

Every control below is enforced in code and proven by a test that CI runs. The identifiers (`NET-1`, `FS-3`, ...) point to [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md), which names the test behind each claim. Anvil holds no certification and has had no independent security assessment.

## What Anvil does

Anvil is one Windows program on a developer's workstation. It lets a language model read, edit and test the code in one project folder.

- It does not run a model. It sends requests to a model endpoint the organization operates and to no other address.
- It works in one loop: the model writes a plan, a person approves it, the model builds. A person also answers before each file change and each command, unless a rule in the user's own configuration already allows that call.
- It has no server, no account, no background process, no self-update and no usage reporting.
- It writes a tamper-evident log of every session on the local machine.

## Why it is safe

Anvil assumes the model can be wrong or manipulated, and that a cloned repository can be hostile. So it does not rely on the model behaving. Each limit below is enforced by Anvil itself, outside the model's control.

| control | what it guarantees | proof |
|---|---|---|
| One network destination | Every request goes through one HTTP client that checks the address before connecting. Only an allowed `host:port` is reachable, over TLS except for loopback and for hosts the user's configuration or the policy exempts. Redirects are never followed. | `NET-1`, `NET-2`, `NET-3`, `NET-7` |
| Keys stay put | The API key is sent only to the endpoint it belongs to, and is redacted if a server echoes it back. It comes from the user's environment or the key file in the user's profile, never a file in the project. | `NET-4`, `KEY-1`, `KEY-2` |
| Clean child processes | Every program Anvil starts gets a cleared environment with no keys or tokens in it, apart from variables the user's configuration names one by one. A build-time scan fails if any code starts a program another way. | `KEY-4` |
| File boundary | File tools open only paths inside the project. Paths are resolved the way Windows resolves them, so junctions, symbolic links, `..`, other drives, UNC and device paths, letter case, trailing dots and spaces, and alternate data streams cannot step outside. | `FS-1`, `FS-2` |
| Secret files | Key and credential files are refused even inside the project, and searches skip them: `.env`, private keys and certificates, key stores, SSH and cloud credential folders, `.git/config`, browser profiles. The policy can add more. | `FS-3` |
| Protected files | File tools never write inside `.git`, never write Anvil's own configuration or records, and never write a file that would change what Anvil is allowed to do. | `FS-4`, `FS-5`, `FS-7` |
| Exact edits | An edit changes only the text it matched. Every other byte, the line endings and a byte order mark stay as they were. | `FS-8` |
| A person approves | Every plan needs a person's approval before anything is built. File changes and commands ask first unless the user's own rules allow them, or the rules of a repository the user has chosen to trust. No flag, policy key or saved answer approves a plan. Anvil refuses to start without a terminal. | `POL-9`, `PERM-3`, `PERM-6`, `PERM-7` |
| Commands are limited | Commands can be turned off, or limited to listed programs that are started directly with no shell, so there are no pipes, redirects or chained commands. No argument may name a path outside the project. | `SH-1`, `SH-2`, `SH-3` |
| Redaction | Known secret shapes are removed from everything the model receives and everything written to disk: API keys, tokens, private key blocks, secret environment values, and patterns the policy adds. | `RED-1`, `RED-2`, `RED-3`, `RED-4` |
| Untrusted data is marked | File contents and command output reach the model inside delimiters carrying a random value the content cannot know, with instructions to treat them as data. | `RED-6` |
| Administrator policy | One file at `C:\ProgramData\anvil\policy.toml` sets the limits. Its path is fixed in the binary. Anvil refuses to start if anyone but an administrator can change the file, or if it does not parse or has an unknown key. Nothing a user or repository sets can loosen it. Where no policy file is installed, the user's own configuration is the limit, and Anvil says so at every start. | `POL-1`, `POL-2`, `POL-3`, `POL-4` |
| Hostile repositories | A cloned repository can only make Anvil stricter. It cannot add a network destination or a key. Anything it ships that could run code, steer the model or allow a tool call takes effect only after the user approves that exact content, and never under a policy that forbids it. | `TRUST-1`, `TRUST-2`, `TRUST-3`, `TRUST-5`, `NET-9` |
| Tamper-evident log | Each session writes a log in which every record carries the hash of the one before, so an edited, removed or reordered record is detected. When the log is required and cannot be written, the session stops. | `AUD-1`, `AUD-2`, `AUD-5`, `AUD-6` |
| Release integrity | Releases are built only from a version tag with locked dependencies, and ship with checksums, a software bill of materials and signed build provenance. Every workflow action is pinned to a commit. Dependencies with a known advisory fail the build. | `SUP-1`, `SUP-2`, `SUP-3`, `SUP-4` |

## What Anvil cannot do

These limits are real. Plan around them.

- **It does not sandbox the programs it starts.** An allowed command runs with the user's own rights. A test file is code, and the model can write it. Anvil controls which program starts and with which arguments. It does not control what that program then does: it can read or write files outside the project and use the network. Where that is unacceptable, turn commands off in the policy, or run Anvil inside a virtual machine the organization provides.
- **It does not keep data from the model endpoint.** Everything a session reads is sent there. Redaction catches known key shapes. It does not catch a password in a configuration file, a connection string, or customer data.
- **It does not prevent prompt injection.** Marking content as data lowers the risk; a model can still follow instructions it reads. The approvals, the file boundary and the command limits are what bound the damage.
- **It does not detect hard links.** The secret and protected file checks look at names. A hard link from an ordinary name to a secret file would be read as ordinary. Creating one takes an approved command.
- **It does not record what a command changed.** The log records each command and its exit code, not the files that command touched.
- **It cannot prove its own log was not cut short or rewritten whole** by someone who can write the file. Point the log's mirror at a folder users can add to but not change, and collect it from there.
- **It does not verify who the user is.** The user and machine names in the log come from the environment. There is no single sign-on.
- **It does not set file permissions.** Its files inherit the access list of their folder.
- **It does not store the key in a credential store.** The key lives in the user's environment.
- **Its binaries are not code-signed** with a publisher certificate. Checksums and build provenance stand in for that.

Three optional features widen what Anvil does. All are off under a policy unless an administrator turns them on: hooks (programs the user's settings name, run around tool calls), skills and subagents (extra instructions for the model), and memory (facts the user chooses to keep between sessions).

## Who is responsible for what

| party | responsible for |
|---|---|
| Anvil | What the model may read, change, run and send on the workstation, enforcing the policy, and the log. |
| The model host | The model server: patching, access, and what it keeps of the prompts it receives. Treat everything a session reads as sent there. |
| The organization | Who may run Anvil and with which policy, the network around it, the Windows account it runs under, collecting the logs, and reviewing changes before they merge. |

## What leaves the machine and what is stored

**Leaves the machine:** requests to the model endpoint, and nothing else. They carry the task, the project's instruction file, the files and command output the tools read, and the conversation so far, after redaction.

**Stored on the machine:**

| what | where |
|---|---|
| Session log, hash-chained | The session folder under the project's `.anvil` folder, or the folder the policy names, with an optional mirror |
| Session transcript | The same folder. The policy chooses full text, sizes and digests only, or nothing |
| Usage counts without content, and diagnostic logs | The project's `.anvil` folder |
| User configuration, the key file, trust decisions and kept memory | The `.anvil` folder in the user's profile |

Nothing stored is uploaded. There is no upload code.

## Reporting a vulnerability

Report privately through GitHub: on the repository's **Security** tab choose **Report a vulnerability**. This opens an advisory only the maintainers can see. Do not open a public issue for a vulnerability.

Include the version (`anvil --version`), whether a policy is installed, and the steps that show the problem.
