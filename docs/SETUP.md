# Setting up Anvil

This document is for the administrator who decides what Anvil may do on a machine. Anvil reads one policy file. Nothing else configures it: there is no user configuration file and no project configuration file. The environment variables Anvil reads are listed at the end of this document; none of them changes what the model may do.

## Where the policy lives

The policy is the file `C:\ProgramData\anvil\policy.toml`. The path is fixed. No flag, environment variable or file moves it.

The file and its folder must be owned by Administrators, SYSTEM or TrustedInstaller, and nobody else may have a right that changes or deletes them. Anvil checks this every time it starts. A folder created under `C:\ProgramData` lets every user add files to it by default, so remove that grant. From an elevated PowerShell:

```powershell
New-Item -ItemType Directory -Force 'C:\ProgramData\anvil'
Copy-Item .\policy.toml 'C:\ProgramData\anvil\policy.toml'
icacls 'C:\ProgramData\anvil' /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX'
icacls 'C:\ProgramData\anvil' /setowner '*S-1-5-32-544' /T
```

Anvil does not run without a policy. When the file is missing, cannot be read, is not safely owned, does not parse, holds an unknown key or names a version other than 2, `anvil run` stops and says what is wrong and what to do.

## Writing a policy

Start from `policy.example.toml` at the root of the repository. Check a draft before installing it:

```text
anvil check draft.toml
```

The command validates the file and prints, in plain sentences, what the policy allows. It applies every check a session applies, so a draft that passes can be used: the endpoint, the proxy, each command pattern and each `[files] deny` pattern are checked here and not later. It prints a `note:` line for a log folder on a network share and for each command pattern that names a subcommand which downloads or installs software. It needs no installed policy and contacts nothing.

After installing the policy, run `anvil check` with no argument on a developer's machine. It reports one row each for the policy file, its ownership, whether it parses, the model endpoint, the model, the key variable and the log folder, and exits 1 when a row fails.

## Every key

An unknown key anywhere in the file is an error that stops Anvil.

| key | default | meaning |
|---|---|---|
| `version` | required | The format of the file. Must be `2`. |
| `[model] endpoint` | required | The base URL of an OpenAI-compatible API. Its scheme, host and port are the only address Anvil may contact. `https` is required, except for `localhost`, `127.0.0.0/8` and `[::1]`. The host is a DNS name, a dotted IPv4 address or a bracketed IPv6 address; an internationalized name (a label that starts with `xn--`) is not accepted. |
| `[model] name` | required | The model name as the server expects it. |
| `[model] context_window` | required | The model's context window, in tokens. |
| `[model] api_key_env` | not set | The name of the environment variable that holds the API key. When it is not set, requests carry no key. The key itself never belongs in the policy file. |
| `[model] ca_bundle` | not set | An absolute path to a PEM file of certificate authorities. When set, it replaces the system trust store. |
| `[model] client_cert`, `client_key` | not set | Absolute paths to a PEM client certificate and its private key, for mutual TLS. Set both or neither. |
| `[model] proxy` | not set | A proxy as `http://host:port` or `https://host:port`: a scheme, a host and an optional port, with no credentials and no path. When set, every request goes through it. It cannot be combined with a plain `http://` endpoint, because the request and its key would cross the proxy unencrypted. When it is not set, Anvil uses no proxy and ignores proxy environment variables. |
| `[model] tool_calls` | `"native"` | How the model writes its tool calls. `"native"` uses the API's tool-call fields. `"text"` is for a model whose server does not parse tool calls: the tools are described in the prompt and the model writes each call as a fenced block in its text. |
| `[logs] dir` | required | An absolute folder. Anvil writes one log file for each session under it. It may be a network share (`\\server\share\...`). |
| `[approvals] edits` | `"each"` | When a person is asked about a file change. `"each"` asks before every change. `"plan"` does not ask about a file the approved plan named, and asks about every other file. |
| `[approvals] commands` | `"each"` | When a person is asked about a command. `"each"` asks before every command. `"plan"` does not ask about a command whose words equal a command the approved plan named, and asks about every other command. |
| `[shell] mode` | `"off"` | `"off"`: Anvil runs no commands. `"allowlist"`: Anvil runs only the commands `allow` lists. |
| `[shell] allow` | none | Command patterns such as `"git status *"`. A pattern is the exact words a command must start with; a final `*` allows further arguments. Needed, and only accepted, with `mode = "allowlist"`. The rules are below. |
| `[files] deny` | none | Patterns of files Anvil never reads, on top of its built-in list of secret files. The rule is below. |
| `[limits] session_tokens` | `2000000` | The number of tokens a session may use before it stops. |
| `[redaction] patterns` | none | Extra shapes to redact, each as `{ kind = "employee-id", regex = "E[0-9]{6}" }`. Redaction of the built-in secret shapes is always on. |

## Approvals

Every request starts with a plan that a person approves or rejects. No key changes that. `[approvals]` decides what happens while an approved plan is built.

- `"each"`, the default: every file change and every command asks a person first, also when the plan named it.
- `"plan"`: a file the approved plan named is changed without asking again, and a command whose words are exactly a command the plan named runs without asking again. Everything else asks.

`edits` and `commands` are set separately. At a prompt a person can also answer for the rest of the task, which covers that one file or that one exact command and nothing wider. Nothing is remembered after the task ends.

## Commands Anvil may run

With `mode = "allowlist"`, a command is one program with plain arguments. Pipes, redirection and chained commands do not exist: a command with such a character is refused. A person is asked before each command unless `[approvals]` says otherwise.

The pattern rules:

1. **Exact words.** A command runs only when its first words are exactly the words of a pattern, in the same order, with nothing inserted. `cargo test *` allows `cargo test -p core` and does not allow `cargo --offline test` or `cargo +nightly test`. Without a final `*` the command must be the pattern and nothing more.
2. **The program word.** The program in a command must be the pattern's program, apart from letter case and a final `.exe`. It is found on `PATH` as `<name>.exe`. Empty and relative `PATH` entries and folders inside the project are not searched, and a program that lies inside the project is not started.
3. **Batch files.** A `.cmd` or `.bat` file starts only when the pattern names it with its suffix: `npm.cmd test *`, not `npm test *`. Windows runs a batch file through `cmd.exe`, so its arguments may not contain `%`, `^`, `&`, `|`, `<`, `>`, `"`, `(`, `)` or `!`.
4. **Name the subcommand.** For a package manager, a build tool or an interpreter, the word after the program must be spelled out; `*` may not stand in for it. `cargo test *` is a pattern; `cargo *` is refused. This applies to `cargo`, `rustup`, `npm`, `npx`, `pnpm`, `yarn`, `node`, `deno`, `bun`, `pip`, `pipx`, `uv`, `poetry`, `dotnet`, `go`, `gradle`, `mvn`, `make`, `just` and similar tools; the full list is `SUBCOMMAND_PROGRAMS` in `crates/anvil-types/src/shell.rs`. For `python` and `py`, write the module as two words or name a script: `python -m pytest *` or `python scripts/check.py *`. `python *` and `python -mpytest *` are refused. A pattern without a final `*` is one fixed command and may hold any words, such as `cargo --version`.
5. **git.** A git pattern names one of the subcommands Anvil's git runs: `status`, `diff`, `log`, `show`, `rev-parse`, `ls-files`, `blame`, `branch`, `add`, `commit`, `restore`, `switch`, `checkout`, `stash`, `merge-base`, `describe`, `shortlog`, `cat-file`, `grep`, `tag`. Anvil's git never contacts a remote, so a pattern that names `push`, `fetch`, `pull`, `clone`, `ls-remote`, `submodule` or `remote` is refused when the policy is validated.
6. **Programs Anvil does not start.** A pattern may not name a shell, a script host, a loader, an installer, a network client or a system configuration tool, whatever words follow: `cmd`, `powershell`, `pwsh`, `bash`, `wsl`, `wscript`, `cscript`, `mshta`, `rundll32`, `regsvr32`, `msiexec`, `certutil`, `bitsadmin`, `winget`, `choco`, `scoop`, `curl`, `wget`, `ssh`, `scp`, `sftp`, `ftp`, `net`, `sc`, `schtasks`, `reg`, `wmic`, `start`, `runas` and the others in `REFUSED_PROGRAMS` in the same file.

A pattern that breaks a rule is refused when the policy is validated, by `anvil check <file>` and when Anvil starts, with a message that names the pattern and says what to write.

A subcommand that downloads or installs, such as `pip install`, `npm.cmd install` or `cargo add`, runs only when a pattern spells it out, and `anvil check` prints a note for such a pattern. A build or test command can still download the dependencies the project declares; where that matters, put the tool's offline option into the pattern, as in `cargo test --offline *` or `dotnet test --no-restore *`.

The arguments after the pattern's words are the model's choice, and Anvil checks each one. An argument is taken apart at `=`, `,`, `;`, `:`, quotes and spaces, and no part may name a path outside the project (an absolute, network or device path, `~`, a `..` or a link that leads out), a file on the secret list or in `[files] deny`, a response file (`@file`) or a variable for the program to expand (`%NAME%`, `$env:NAME`). git pathspec magic (`:(glob)`, `:/`, `:!`, `:^`) is refused. This is a check of the words on the command line. It cannot see what a program reads because of its own configuration files or its environment.

A program that is allowed runs with the developer's rights. Anvil does not isolate it.

## Files Anvil never reads

A `[files] deny` pattern is matched like a `.gitignore` line, against the path from the project root, without regard to letter case.
A pattern without `/` matches that name at any depth; a pattern with `/` starts at the project root, and a leading `/` anchors a single name there. `*` and `?` stay inside one name, and `dir/**` matches everything below `dir`.
Examples: `"*.kdbx"` denies every KeePass file in the project; `"private/**"` denies everything below the folder `private` in the project root.

## The session log

Each session writes one file: `<dir>\<YYYY-MM-DD>\<HHMMSS>-<user>-<session id>.jsonl`, using the local date and time the session started. [LOG_FORMAT.md](LOG_FORMAT.md) describes every line, and holds a block of instructions for a model that reviews the logs.

The log holds what was asked and what was done, in full after redaction: each request, each plan, the arguments of every tool call and the first 2,000 characters of each command's output. It therefore holds source code. Give read access to the folder only to the people who review the logs.

The people who run Anvil need the right to create files under `dir` and to append to the files they created. The recommended place is a folder or a share where users can add files but cannot change or delete them. The reason is that the hashes in a log use no key: someone who can rewrite a file can change a line and recompute every hash after it. A log in such a folder cannot be rewritten by the person it describes. `anvil check` says in its `log folder` row when the folder is a share.

Anvil never deletes, rotates or rewrites a log, and has no setting for any of it. How long logs are kept, and when they are moved or archived, is decided by whoever owns the folder. The log folder is the one path Anvil writes outside the project; its file tools never write there, and a session stops at once when a line of its log cannot be written.

Verify a log, or every log under a folder, with:

```text
anvil check --log C:\ProgramData\anvil\logs
```

The command exits 1 at the first line that does not fit the chain, and names the file, the line and what is wrong. It needs no installed policy.

## Environment variables Anvil reads

| variable | what it is used for |
|---|---|
| The variable `[model] api_key_env` names | The API key. |
| `USERNAME`, `COMPUTERNAME` | The user and machine named on each log line and in the log file name. |
| `NO_COLOR` | When set, the UI draws without color. |
| `PATH` | Finding an allowed program, by the rules above. |

Anvil also reads the value of every variable in its environment for one purpose: to redact the values of variables whose names look secret from what the model receives. A program Anvil starts gets a fixed list of variables (`BASE_VARS` in `crates/anvil-types/src/child_env.rs`) and no other. No variable moves the policy, approves anything or adds an address or a command.
