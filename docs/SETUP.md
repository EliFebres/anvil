# Setting up Anvil

This document is for the administrator who decides what Anvil may do on a machine. Anvil reads one policy file. Nothing else configures it: there is no user configuration file, no project configuration file and no environment variable that changes its behaviour, except the one variable the policy names for the API key.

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

The command validates the file and prints, in plain sentences, what the policy allows. It needs no installed policy and contacts nothing.

After installing the policy, run `anvil check` with no argument on a developer's machine. It reports one row each for the policy file, its ownership, whether it parses, the model endpoint, the model, the key variable and the log folder, and exits 1 when a row fails.

## Every key

An unknown key anywhere in the file is an error that stops Anvil.

| key | default | meaning |
|---|---|---|
| `version` | required | The format of the file. Must be `2`. |
| `[model] endpoint` | required | The base URL of an OpenAI-compatible API. Its scheme, host and port are the only address Anvil may contact. `https` is required, except for `localhost`, `127.0.0.0/8` and `[::1]`. |
| `[model] name` | required | The model name as the server expects it. |
| `[model] context_window` | required | The model's context window, in tokens. |
| `[model] api_key_env` | not set | The name of the environment variable that holds the API key. When it is not set, requests carry no key. The key itself never belongs in the policy file. |
| `[model] ca_bundle` | not set | An absolute path to a PEM file of certificate authorities. When set, it replaces the system trust store. |
| `[model] client_cert`, `client_key` | not set | Absolute paths to a PEM client certificate and its private key, for mutual TLS. Set both or neither. |
| `[model] proxy` | not set | An `http://` or `https://` proxy URL without credentials. When set, every request goes through it. When it is not set, Anvil uses no proxy and ignores proxy environment variables. |
| `[model] tool_calls` | `"native"` | How the model writes its tool calls. `"native"` uses the API's tool-call fields. `"text"` is for a model whose server does not parse tool calls: the tools are described in the prompt and the model writes each call as a fenced block in its text. |
| `[logs] dir` | required | An absolute folder. Anvil writes one log file for each session under it. |
| `[approvals] edits` | `"each"` | When a person is asked about a file change. `"each"` asks before every change. `"plan"` does not ask about a file the approved plan named, and asks about every other file. |
| `[approvals] commands` | `"each"` | When a person is asked about a command. `"each"` asks before every command. `"plan"` does not ask about a command whose words equal a command the approved plan named, and asks about every other command. |
| `[shell] mode` | `"off"` | `"off"`: Anvil runs no commands. `"allowlist"`: Anvil runs only the commands `allow` lists. |
| `[shell] allow` | none | Command patterns such as `"git status *"`. A pattern is the words a command must start with; a final `*` allows further arguments. Needed, and only accepted, with `mode = "allowlist"`. |
| `[files] deny` | none | Glob patterns of files Anvil never reads, on top of its built-in list of secret files. |
| `[limits] session_tokens` | `2000000` | The number of tokens a session may use before it stops. |
| `[redaction] patterns` | none | Extra shapes to redact, each as `{ kind = "employee-id", regex = "E[0-9]{6}" }`. Redaction of the built-in secret shapes is always on. |

## Commands Anvil may run

With `mode = "allowlist"`, a command is one program with plain arguments. It is started directly, with no shell, so pipes, redirection and chained commands do not exist. A command runs only when it starts with the words of a pattern, and a person is asked before each one.

A program that fetches from the network, installs software or raises privileges is refused under a broad pattern. `pip *` does not allow `pip install`; write `pip install *` to allow it. git never contacts a remote, whatever the pattern says.

A program that is allowed runs with the developer's rights. Anvil does not isolate it.

## The session log

Each session writes one file: `<dir>\<YYYY-MM-DD>\<HHMMSS>-<user>-<session id>.jsonl`, using the local date and time the session started. The people who run Anvil need the right to create and append files under `dir`. Anvil never changes a log through its file tools, and a session stops when its log cannot be written.

Verify a log, or every log under a folder, with:

```text
anvil check --log C:\ProgramData\anvil\logs
```

The command exits 1 at the first record that does not fit the chain, and names the file and the line.
