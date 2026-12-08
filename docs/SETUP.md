# Setting up Anvil

This document is for the administrator who decides what Anvil may do on a machine. Anvil reads one policy file, `C:\ProgramData\anvil\policy.toml`. The path is fixed, and nothing else configures Anvil: there is no user configuration file and no project configuration file. Without a usable policy `anvil run` does not start and says what is wrong. [USAGE.md](USAGE.md) is for the developer who then runs it.

## 1. Verify the release

Download `anvil-x86_64-pc-windows-msvc.exe` and `SHA256SUMS` from the release page, then:

```powershell
(Get-FileHash .\anvil-x86_64-pc-windows-msvc.exe -Algorithm SHA256).Hash   # compare with its line in SHA256SUMS
gh attestation verify .\anvil-x86_64-pc-windows-msvc.exe --repo EliFebres/anvil
```

The first command shows the file is the one the release lists. The second shows it was built by this repository's release workflow from a version tag. The binaries carry no publisher signature.

## 2. Install the binary

Anvil is one file with no installer. Copy it to a folder users can read and not write, name it `anvil.exe`, and put that folder on `PATH`:

```powershell
New-Item -ItemType Directory -Force 'C:\Program Files\Anvil'
Copy-Item .\anvil-x86_64-pc-windows-msvc.exe 'C:\Program Files\Anvil\anvil.exe'
```

## 3. Write and install the policy

There are two ways, and they give the same result. The wizard is a convenience, not a requirement.

### With `anvil setup`

Run `anvil setup` in a terminal. It asks one question at a time in plain lines, so it works over a remote session. Enter accepts the answer shown in brackets, and an answer that cannot be used is asked again with the reason. The policy file is not written before the last step; step 5 creates the log folder when you agree to it.

| step | question | Enter gives |
|---|---|---|
| 1 | Where the models run: a server the organization hosts, or Microsoft Foundry. The answer decides steps 2 to 4; this table shows them for a server the organization hosts. | a server the organization hosts |
| 2 | The model endpoint: the base URL of the OpenAI-compatible server. Plain `http` is accepted only for this machine. | `http://127.0.0.1:8000/v1` |
| 3 | Whether the endpoint needs a key, and the name of the environment variable that holds it. The wizard never asks for the key, never prints it and never stores it. If the variable is set in the wizard's terminal, the key is sent to the endpoint in step 4 and nowhere else. | yes, `ANVIL_API_KEY` |
| 4 | The model. The wizard asks the endpoint, at the address typed and then with `/v1` added, which models it serves, and you pick one by number. The context window is read from the server, or asked for when the server reports none. If the endpoint does not answer, the wizard says why and offers to try again, to take another address, or to go on with a model name you type. | the first model; 32768 tokens |
| 5 | The log folder, and whether to create it now and test that a file can be added there. The test file removes itself. | `C:\ProgramData\anvil\logs`, yes |
| 6 | File changes: `each` asks before every change; `plan` lets an approved plan cover the files it names. | `each` |
| 7 | Commands: `on` or `off`. On starts with read-only git (`git status *`, `git diff *`, `git log *`, `git show *`). You may add the test and lint commands of Python, Rust, Node and .NET by number; the wizard shows each command it would add, and none of them downloads or installs packages by name. Then `each` or `plan` for commands, as in step 6. | `on`, no language, `each` |
| 8 | Extra files that are never read, as patterns separated by commas. | none |
| 9 | The session token limit. | 2000000 |
| 10 | Review: the whole file, what it allows in plain sentences, then a confirmation. | |

For Microsoft Foundry, steps 2 to 4 are these, and the wizard contacts nothing; `anvil check` tests the deployments afterwards:

| step | question | Enter gives |
|---|---|---|
| 2 | The name of the Foundry resource. | no default |
| 3 | Sign-in: `entra` or `key`. With `entra` the wizard says whether the Azure CLI is at its standard place on this machine, and takes the full path of `az.cmd` when it is not. With `key` it asks for the name of the environment variable that holds the key, and does not read it. | `entra` |
| 4 | The planner deployment: its name, its route (`claude` or `openai`) and its context window. Then whether a second deployment builds the plan, and the same three answers for it. | `claude`, 200000; yes; `openai`, 128000 |

What happens after the confirmation depends on the terminal:

- **Elevated, without `--output`.** The wizard installs the file at `C:\ProgramData\anvil\policy.toml`, makes Administrators the owner of the file and its folder, turns inheritance off, grants full control to Administrators and SYSTEM and read to Users, then runs the ownership check Anvil runs at every start and reports the result.
- **Not elevated, or with `--output <file>`.** The wizard writes the file where asked (`policy.toml` in the current folder by default) and prints the commands that install it, so the file can be reviewed first.

An existing policy, at the fixed path or at `--output`, is never replaced without the differences shown line by line and a confirmation whose default is no. Answering no leaves the file untouched and exits 1. `anvil setup` also works when no policy is installed or the installed one is invalid; it then says what is wrong with that file in the review step. Without a terminal on standard input it exits 1 and names the other way.

### By hand

Copy `policy.example.toml` from the repository, edit it, and validate it:

```text
anvil check draft.toml
```

The command applies every check a session applies and prints what the policy allows, with a `note:` line for a log folder on a network share and for a pattern that names a subcommand which downloads or installs software. It needs no installed policy and contacts nothing. Install the file with these commands in an elevated PowerShell, or with any software distribution tool that produces the same owner and access list. `anvil setup` runs the same four `icacls` steps when it installs, and prints these commands when it does not:

```powershell
New-Item -ItemType Directory -Force 'C:\ProgramData\anvil'
Copy-Item -LiteralPath .\draft.toml -Destination 'C:\ProgramData\anvil\policy.toml'
icacls.exe 'C:\ProgramData\anvil' /setowner '*S-1-5-32-544'
icacls.exe 'C:\ProgramData\anvil\policy.toml' /setowner '*S-1-5-32-544'
icacls.exe 'C:\ProgramData\anvil' /reset
icacls.exe 'C:\ProgramData\anvil\policy.toml' /reset
icacls.exe 'C:\ProgramData\anvil' /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX'
icacls.exe 'C:\ProgramData\anvil\policy.toml' /inheritance:r /grant:r '*S-1-5-32-544:F' '*S-1-5-18:F' '*S-1-5-32-545:RX'
anvil check
```

The file and its folder must be owned by Administrators, SYSTEM or TrustedInstaller, and nobody else may have a right that changes or deletes them. A folder created under `C:\ProgramData` lets every user add files to it by default, which is why inheritance is turned off. The two `/reset` lines drop any entry added to the folder or the file by hand, since `/grant:r` replaces only the entries of the names it is given. `anvil check` with no argument reports one row each for the policy file, its ownership, whether it parses, the endpoint, the model, the key variable and the log folder, and one `commands` row for each pattern that names a subcommand which downloads or installs. Run it on a developer's machine after installing.

## Every key

An unknown key anywhere in the file is an error that stops Anvil.

| key | default | meaning |
|---|---|---|
| `version` | required | The format of the file. Must be `2`. |
| `[model] provider` | `"openai-compatible"` | Who serves the models. `"openai-compatible"` is a server the organization hosts, at `endpoint`. `"azure-foundry"` is a Microsoft Foundry resource, named by `resource`. |
| `[model] endpoint` | required with `openai-compatible` | The base URL of an OpenAI-compatible API. Its scheme, host and port are the only address Anvil may contact. `https` is required, except for `localhost`, `127.0.0.0/8` and `[::1]`. The host is a DNS name, a dotted IPv4 address or a bracketed IPv6 address; an internationalized name (a label that starts with `xn--`) is not accepted. Not accepted with `azure-foundry`. |
| `[model] resource` | required with `azure-foundry` | The name of the Foundry resource: 2 to 64 letters, digits and hyphens. Anvil builds its addresses from this name and nothing else; "Microsoft Foundry" below has the rule. |
| `[model] auth` | required with `azure-foundry` | How requests to the resource are authenticated. `"entra"` sends an Entra ID access token of the signed-in user, which Anvil asks the Azure CLI for; no key exists. `"api_key"` sends the key that `api_key_env` names. There is no default, so a static key is used only when the policy says so. |
| `[model] azure_cli` | not set | With `auth = "entra"`, the full path of the Azure CLI's `az.cmd`. When it is not set, Anvil uses the standard install location. "Signing in with Entra ID" below has the rules. |
| `[model] name`, `context_window` | not set | One model for both steps, on the OpenAI-compatible route: its name as the server expects it and its context window in tokens. Set both, or set `[model.planner]` and `[model.executor]` instead. |
| `[model.planner] api`, `[model.executor] api` | `"openai"` | The route the model of that step is served through. `"openai"` is OpenAI-compatible chat completions. `"anthropic"` is the Anthropic Messages API, for Claude models, and needs `azure-foundry`. |
| `[model.planner] deployment`, `context_window` | required in the table | The model that writes the plan: the deployment or model name sent in each request, and its context window in tokens. |
| `[model.executor] deployment`, `context_window` | required in the table | The model that builds the approved plan. When only one of the two tables is present, its model does both steps. |
| `[model] api_key_env` | not set | The name of the environment variable that holds the API key. When it is not set, requests carry no key. The key itself never belongs in the policy file. An OpenAI-compatible server receives it as a bearer token; a Foundry resource receives it in the `api-key` header on the OpenAI route and in `x-api-key` on the Claude route. |
| `[model] ca_bundle` | not set | An absolute path to a PEM file of certificate authorities. When set, it replaces the system trust store. |
| `[model] extra_roots` | not set | An absolute path to a PEM file of certificate authorities trusted in addition to the Windows certificate store. Use it for the root of a TLS inspection proxy that is not installed in the store. It cannot be set together with `ca_bundle`. |
| `[model] client_cert`, `client_key` | not set | Absolute paths to a PEM client certificate and its private key, for mutual TLS. Set both or neither. Not accepted with `azure-foundry`. |
| `[model] proxy` | not set | A proxy as `http://host:port` or `https://host:port`: a scheme, a host and an optional port, with no credentials and no path. When set, every request goes through it. It cannot be combined with a plain `http://` endpoint, because the request and its key would cross the proxy unencrypted. When it is not set, Anvil uses no proxy and ignores proxy environment variables. |
| `[model] tool_calls` | `"native"` | How a model on the OpenAI-compatible route writes its tool calls. `"native"` uses the API's tool-call fields. `"text"` is for a model whose server does not parse tool calls: the tools are described in the prompt and the model writes each call as a fenced block in its text. |
| `[logs] dir` | required | An absolute folder. Anvil writes one log file for each session under it. It may be a network share (`\\server\share\...`). |
| `[approvals] edits` | `"each"` | When a person is asked about a file change. `"each"` asks before every change. `"plan"` does not ask about a file the approved plan named, and asks about every other file. |
| `[approvals] commands` | `"each"` | When a person is asked about a command. `"each"` asks before every command. `"plan"` does not ask about a command whose words equal a command the approved plan named, and asks about every other command. |
| `[shell] mode` | `"off"` | `"off"`: Anvil runs no commands. `"allowlist"`: Anvil runs only the commands `allow` lists. |
| `[shell] allow` | none | Command patterns such as `"git status *"`. A pattern is the exact words a command must start with; a final `*` allows further arguments. Needed, and only accepted, with `mode = "allowlist"`. The rules are below. |
| `[shell] rules` | none | Written as `[[shell.rules]]` tables, one for a program: `program`, `refuse_flags` (flags that program may never carry) and `allow_flags` (built-in inline-code refusals lifted for that program). Only accepted with `mode = "allowlist"`. The rules are below. |
| `[files] deny` | none | Patterns of files Anvil never reads, on top of its built-in list of secret files. The rule is below. |
| `[limits] session_tokens` | `2000000` | The number of tokens a session may use, counted across the planner and the executor. The request that reaches the limit finishes, the task ends, and the session stops with the reason on screen and `token_limit` in the log. Nothing but this key sets the limit. |
| `[redaction] patterns` | none | Extra shapes to redact, each as `{ kind = "employee-id", regex = "E[0-9]{6}" }`. Redaction of the built-in secret shapes is always on. |

Every request starts with a plan that a person approves or rejects; no key changes that. `[approvals]` decides only what happens while an approved plan is built. At a prompt a person can also answer for the rest of the task, which covers that one file or that one exact command. Nothing is remembered after the task ends.

## Signing in with Entra ID

With `auth = "entra"` there is no key to distribute. Each developer installs the Azure CLI, runs `az login` once, and needs a role on the Foundry resource that allows inference. At the start of a session Anvil runs `az account get-access-token --resource https://ai.azure.com --output json` and sends the token it prints as a bearer token to the Foundry addresses of the policy, and nowhere else. Anvil does not contact the Microsoft sign-in service and holds no refresh token; the Azure CLI does both.

- The program started is `az.cmd` at `[model] azure_cli`, or at `C:\Program Files\Microsoft SDKs\Azure\CLI2\wbin\az.cmd`, or the same path under `C:\Program Files (x86)`. `PATH` is not searched, and a file inside the project folder is refused.
- Its arguments are fixed in the code. No policy key, user input or model output adds one.
- It starts from the same cleared environment as every program Anvil starts, so it receives the user's profile folders, where the Azure CLI keeps its sign-in, and no proxy variable. Where the Azure CLI needs a proxy to reach the sign-in service, set it in the Azure CLI's own configuration.
- The token is kept in memory, replaced five minutes before it expires, and redacted by its exact value from everything the model receives, the screen and the log.

When nobody is signed in, or the sign-in has expired, the session does not start and the message says to run `az login`.

## Certificates

Anvil always verifies the server's certificate, and no policy key turns that off. Without a key it verifies against the Windows certificate store, so behind a TLS inspection proxy whose root certificate the organization has installed in the store, Anvil works with no extra setup. `[model] extra_roots` adds the authorities of one PEM file to the store for Anvil alone. `[model] ca_bundle` is stricter: only the authorities in its file are trusted, and the store is not consulted. A file that cannot be read or holds no certificate stops the session with a message that names the key.

## Microsoft Foundry

With `provider = "azure-foundry"` the policy names a resource, not a URL, and Anvil builds the addresses:

| route | a model uses it when | address |
|---|---|---|
| OpenAI-compatible | its `api` is `"openai"`, or the policy sets `[model] name` | `https://<resource>.openai.azure.com/openai/v1` |
| Claude | its `api` is `"anthropic"` | `https://<resource>.services.ai.azure.com/anthropic/v1` |

An address is allowed only when a configured model uses its route, so a policy whose two models are both on the OpenAI route allows one host. The deployment name goes in each request's `model` field. A resource name that holds anything but letters, digits and hyphens is refused when the policy is read, so the name cannot choose another host. `anvil setup` writes a Foundry policy when its first answer is Microsoft Foundry, and [policy.foundry.example.toml](../policy.foundry.example.toml) is a complete one to edit by hand.

## The pattern rules

With `mode = "allowlist"`, a command is one program with plain arguments. Pipes, redirection and chained commands do not exist.

1. **Exact words.** A command runs only when its first words are exactly the words of a pattern, in the same order, with nothing inserted. `cargo test *` allows `cargo test -p core` and does not allow `cargo --offline test`. Without a final `*` the command must be the pattern and nothing more.
2. **The program word.** The program in a command must be the pattern's program, apart from letter case and a final `.exe`. It is found on `PATH` as `<name>.exe`. Empty and relative `PATH` entries and folders inside the project are not searched.
3. **Batch files.** A `.cmd` or `.bat` file starts only when the pattern names it with its suffix: `npm.cmd test *`, not `npm test *`. Windows runs a batch file through `cmd.exe`, so its arguments may not contain `%`, `^`, `&`, `|`, `<`, `>`, `"`, `(`, `)` or `!`.
4. **Name the subcommand.** For a package manager, a build tool or an interpreter, the word after the program must be spelled out: `cargo test *` is a pattern, `cargo *` is refused. The list is `SUBCOMMAND_PROGRAMS` in `crates/anvil-types/src/shell.rs`. For `python` and `py`, write the module as two words or name a script: `python -m pytest *`. A pattern without a final `*` is one fixed command and may hold any words.
5. **git.** A git pattern names one of the subcommands Anvil's git runs (`GIT_SUBCOMMANDS` in the same file). Anvil's git never contacts a remote, so `push`, `fetch`, `pull`, `clone`, `ls-remote`, `submodule` and `remote` are refused. `git diff`, `git log`, `git show` and `git grep` read paths only after `--`, as in `git diff -- src/lib.rs`, and leave secret and denied files out of what they print. An argument that names a file object by itself, a pathspec with `*`, `?` or `[`, `--follow`, `--full-diff`, `--raw`, an option that checks a signature and `git stash show` are refused.
6. **Programs Anvil does not start.** A pattern may not name a shell, a script host, a loader, an installer, a network client or a system configuration tool, such as `cmd`, `powershell`, `bash`, `wsl`, `msiexec`, `certutil`, `winget`, `curl`, `ssh`, `reg` and the others in `REFUSED_PROGRAMS`.
7. **A command a person can read.** A command that holds a control character such as a tab, an invisible or text-direction character, a space character other than the plain space, a run of more than 8 spaces or more than 2,000 characters is refused.

A pattern that breaks a rule is refused by `anvil check <file>`, by `anvil setup` and when Anvil starts, with a message that names the pattern. A subcommand that downloads or installs, such as `pip install`, runs only when a pattern spells it out, and `anvil check` points it out. A build or test command can still download the dependencies the project declares; where that matters, put the tool's offline option into the pattern, as in `cargo test --offline *`.

The arguments after the pattern's words are the model's choice, and Anvil checks each one. No part of an argument may name a path outside the project, a file on the secret list or in `[files] deny`, a git directory, the policy file, the log folder, a response file (`@file`) or a variable for the program to expand (`%NAME%`, `$NAME`, `${NAME}`). `--config` for cargo and ruff, an MSBuild property such as `-p:Name=value` and `--script-shell` are refused, because they set configuration the check cannot see; such settings belong in the project's own configuration files, where a change is a diff a person approves. This is a check of the words on the command line. An allowed program runs with the developer's rights, a test file is code the model can write, and Anvil does not isolate what the program then does.

### Flags

A flag that makes a program run code written on the command line is refused whatever the pattern: `-c` for Python, `-e`, `--eval`, `-p` and `--print` for node and bun, `eval` for deno, `-e` for perl, ruby, lua and Rscript, `-r` for php, `--eval` for make and `-E` for cmake. `[[shell.rules]]` changes this for one program:

```toml
[[shell.rules]]
program = "node"
refuse_flags = ["--inspect", "--inspect-brk"]   # never, on top of the built-in flags
allow_flags = ["-p"]                             # lifts a built-in refusal for node
```

`allow_flags` takes only a flag from the list above for that program, and `anvil check` prints a note for each one. No rule lifts a path, secret or git rule. These rules judge the words of a command. They are not a sandbox: an allowed test runner or build tool runs the code of the project with the rights of the user.

## The deny-pattern rule

A `[files] deny` pattern is matched like a `.gitignore` line, against the path from the project root, without regard to letter case. A pattern without `/` matches that name at any depth; a pattern with `/` starts at the project root. `*` and `?` stay inside one name, and `dir/**` matches everything below `dir`. Examples: `"*.kdbx"` denies every KeePass file in the project; `"private/**"` denies everything below the folder `private`. An absolute path, `..`, `[...]`, `{...}` and a leading `!` are refused.

## The log folder and its permissions

Each session writes one file, `<dir>\<YYYY-MM-DD>\<HHMMSS>-<user>-<session id>.jsonl`. [LOG_FORMAT.md](LOG_FORMAT.md) describes every line. The log holds each request, each plan, the arguments of every tool call and the first 2,000 characters of each command's output, in full after redaction. It therefore holds source code: give read access only to the people who review the logs.

The people who run Anvil need the right to add a folder and a file under `dir`. They should not be able to change or delete a file afterwards, because the hashes in a log use no key: someone who can rewrite a file can recompute them. A session keeps its log open from start to end, so it needs no right on the file once it is created. These commands, from an elevated PowerShell, set that up for a local folder:

```powershell
New-Item -ItemType Directory -Force 'C:\ProgramData\anvil\logs'
icacls.exe 'C:\ProgramData\anvil\logs' /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(CI)(RX,WD,AD)' '*S-1-3-4:(OI)(CI)(IO)(RC)'
```

Users may then list the folder and add folders and files. They cannot read, change or delete a log, their own included, and as its owner they cannot change its access list. A log folder inside `C:\ProgramData\anvil` needs this grant of its own: the policy folder lets users read and nothing more, and `anvil setup` says so when it applies. `anvil check` creates the folder when it does not exist, tests it by adding a file that removes itself, which also works in such a folder, and says when the folder is a network share. This access list was tried by hand on Windows 11; no test in the repository applies it.

Anvil never deletes, rotates or rewrites a log. How long logs are kept is decided by whoever owns the folder. Verify one log, or every log under a folder, with `anvil check --log C:\ProgramData\anvil\logs`; it exits 1 at the first line that does not fit the chain and names the file and the line. It also fails for a line added after the end of a session and for a log whose file name does not carry the user and the session of its lines.

## Environment variables Anvil reads

| variable | what it is used for |
|---|---|
| The variable `[model] api_key_env` names | The API key. `anvil setup` reads it only to ask the endpoint for its models. |
| none for `auth = "entra"` | The access token comes from the Azure CLI's output, never from a variable. |
| `USERNAME`, `COMPUTERNAME` | The user and machine named on each log line. The user is also part of the log file name. |
| `USERDOMAIN` | With `USERNAME`, the Windows account (`DOMAIN\user`) on the first line of each log. |
| `NO_COLOR` | When set to anything but an empty value, the UI draws without color. |
| `PATH` | Finding an allowed program, by the rules above. |

Anvil also reads the value of every variable in its environment for one purpose: to redact the values of variables whose names look secret from what the model receives. A command Anvil starts for the model gets a fixed list of variables (`BASE_VARS` in `crates/anvil-types/src/child_env.rs`) plus `PYTHONDONTWRITEBYTECODE=1`, and no other. No variable moves the policy, approves anything or adds an address or a command.

## Upgrading

Anvil does not update itself. To upgrade, verify the new release as in step 1, replace `anvil.exe`, and run `anvil check`. A policy format that a new version does not read is reported by the `parse` row, with what to write.
