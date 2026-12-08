<div align="center">

![Anvil](assets/anvil-banner.png)

# A coding agent harness for open-weight models in regulated, restricted-network environments

</div>

## Overview

Anvil is a command-line program, one binary, that runs on a developer's Windows machine. It lets a language model read, edit and test the code in one project folder, under rules an administrator sets in one policy file.

- **It is** a harness around models the organization hosts. It sends requests only to the addresses the policy gives: one self-hosted OpenAI-compatible server, or the deployments of one Microsoft Foundry resource. It asks a person before anything changes and writes a log of every session.
- **It can use two models.** A stronger model writes the plan and a cheaper one builds it. The stronger model takes over a step of the build only when a person says so.
- **It is not** a model, a server or a service. It has no account, no background process, no usage reporting and no self-update. It does not run unattended: every session needs a person at a terminal, and no session starts without a policy file.
- It holds no certification and has had no independent security assessment.

Anvil runs on 64-bit Windows. Linux and macOS are not supported in this version.

## How it works

```mermaid
flowchart LR
    dev([Developer])
    subgraph anvil ["Anvil, on the developer's machine"]
        direction LR
        plan["1. Plan<br/>read-only"] --> approve{"2. Approve"}
        approve -- "yes" --> build["3. Build"]
        approve -- "send back" --> plan
    end
    files[("Project files")]
    model["Model endpoint<br/>hosted by the organization"]
    log[("Log folder")]
    dev -- "request, approvals" --> anvil
    anvil -- "read, change, run listed commands" --> files
    anvil -- "HTTPS, the policy's addresses only" --> model
    anvil -- "a line for each event" --> log
```

In text: the developer types a request. Anvil has the model read the project and write a plan, with read-only tools. The developer approves the plan, sends it back or rejects it; nothing approves a plan in advance. Then the model builds: it changes project files and runs the commands the policy lists. By default each change and each command asks the developer first. An administrator can instead set the policy so that approving a plan also approves the exact files and the exact commands that plan listed; anything the plan did not list still asks.

Anvil's requests go only to the `host:port` of the model endpoint, over HTTPS (plain HTTP only to the same machine). That limit covers Anvil itself, not a program it starts: an allowed command can use the network like any program the developer runs. Every event is written, as it happens, to one log file for the session in the folder the policy names. The log holds the requests, the plans, the text written to files and the start of each command's output, so the log folder needs the same protection as the source code.

## Why it is safe

Anvil assumes the model can be wrong or manipulated, and that a cloned repository can be hostile. So Anvil's own code enforces every limit below, and the model cannot talk its way past one. Each limit has a test; the identifier in brackets finds it in [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md).

**Policy: an administrator sets the rules**

- Anvil does not start without a policy file, and refuses one that a normal user can change. (POL-4)
- Nothing in a project folder configures Anvil, adds a command or approves anything. (REPO-1)

**Network: where requests go**

- Anvil sends requests only to the addresses in the policy. Any other host or port is refused before a connection opens. (NET-1)
- Server certificates are always verified. No setting turns that off. (NET-13)

**Approval: a person decides**

- While the model writes a plan, it has read-only tools. It cannot change a file or run a command. (PERM-7)
- Nothing is built until a person approves the plan. No flag or setting skips that. (POL-9)
- A session ends when it has used the tokens the policy gives it. (POL-10)

**Files: what the model can touch**

- File tools open only paths inside the project folder. (FS-1)
- Key and credential files are refused, inside the project too. (FS-3)
- `/undo` restores what a task changed through the file tools, byte for byte. (UNDO-1)

**Commands: what the model can run**

- A program runs only when the policy lists it, and it is started directly, with no shell. (SH-2)
- A started program does not see the API key. (KEY-4)
- Every started program ends when Anvil ends. (SH-18)

**Logging: what is recorded**

- Every session writes one log, and each line carries the hash of the line before it, so an edited, removed or reordered line is detected. (LOG-1)
- Known secret shapes are removed from the log and from what is sent to the model. (LOG-12)

[SECURITY.md](SECURITY.md) explains every control and, under "What Anvil cannot do", lists the limits of this design. The most important one: Anvil does not sandbox the programs it starts. Anvil claims compliance with no standard.

## Install and set up

1. **Download and verify the release.** Take `anvil-x86_64-pc-windows-msvc.exe` and `SHA256SUMS` from the release page.

   ```powershell
   (Get-FileHash .\anvil-x86_64-pc-windows-msvc.exe -Algorithm SHA256).Hash   # compare with its line in SHA256SUMS
   gh attestation verify .\anvil-x86_64-pc-windows-msvc.exe --repo EliFebres/anvil
   ```

2. **Put `anvil.exe` on the machine**, from an elevated terminal, in a folder users can read and not write, and put that folder on `PATH`.

   ```powershell
   New-Item -ItemType Directory -Force 'C:\Program Files\Anvil'
   Copy-Item .\anvil-x86_64-pc-windows-msvc.exe 'C:\Program Files\Anvil\anvil.exe'
   ```

3. **Write and install the policy.** In an elevated terminal, run `anvil setup`. It asks for the endpoint, the model, the log folder and what to allow, shows the finished file, and installs it as `C:\ProgramData\anvil\policy.toml`. Editing [policy.example.toml](policy.example.toml) by hand, validating it with `anvil check <file>` and installing it gives the same result.
   For Microsoft Foundry, copy [policy.foundry.example.toml](policy.foundry.example.toml), set the resource and the two deployment names, validate it with `anvil check <file>` and install it the same way. With `auth = "entra"` each developer runs `az login` once and no key exists.
4. **Set the key variable for developers**, if the endpoint needs a key. The environment variable the policy names (`ANVIL_API_KEY` in the example) holds it. Anvil never writes the key to the policy, the log or any other file.
5. **Run `anvil check`** on a developer's machine. It reports on the policy file, who can change it, the endpoint, the model, the key variable and the log folder, with a fix for each failed row.
6. **Developers run `anvil run`** in a project folder.

[docs/SETUP.md](docs/SETUP.md) has each step in full, every policy key, and the permissions of the log folder.

## Using it

```powershell
cd C:\src\some-project
anvil run "add a --json flag to the list command"
```

The session shows the plan and waits for `y`, `f` (send back with feedback) or `n`. During the build each file change is shown as a diff and each command in full before it asks; when no diff can be computed, the prompt says so and shows what would be written. A finish summary ends the task, the session waits for the next request, and `/undo` takes back the changes the last task made through Anvil's file tools. `anvil check --log <file or folder>` verifies the hash chain of session logs. [docs/USAGE.md](docs/USAGE.md) covers the session and its keys.

### What a session looks like

<p align="center">
  <img src="assets/screens/startup.svg" alt="The startup screen" width="49%">
  <img src="assets/screens/plan-approval.svg" alt="A plan waiting for approval" width="49%">
</p>
<p align="center">
  <img src="assets/screens/build-diff.svg" alt="A build with the diff of a change" width="49%">
  <img src="assets/screens/command-permission.svg" alt="The permission prompt for a command" width="49%">
</p>

Top: the startup screen and a plan waiting for approval. Bottom: the diff of a change and the prompt for a command. Anvil's own UI code draws the pictures from a made-up session.

## Documentation

- [SECURITY.md](SECURITY.md): what Anvil does and cannot do
- [docs/SETUP.md](docs/SETUP.md): installing, and every policy key
- [docs/USAGE.md](docs/USAGE.md): a session, approvals and keys
- [docs/LOG_FORMAT.md](docs/LOG_FORMAT.md): every line of the session log
- [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md): threats, mitigations and residual risk
- [docs/CONTROLS.md](docs/CONTROLS.md): the NIST controls the features support
- [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md): every security claim with its test
- [docs/CODE_MAP.md](docs/CODE_MAP.md): every module, and a reading order
- [docs/FOUNDRY_CHECKLIST.md](docs/FOUNDRY_CHECKLIST.md): manual test of a Foundry installation
- [ROADMAP.md](ROADMAP.md): what Anvil does not do yet
- [CHANGELOG.md](CHANGELOG.md): what changed in each version

Anvil is a Rust workspace; [CLAUDE.md](CLAUDE.md) holds the conventions, and `just check` runs formatting, clippy and the tests. License: MIT or Apache-2.0, at your option ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
