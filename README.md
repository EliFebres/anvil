<div align="center">

![Anvil](assets/anvil-banner.png)

# A coding agent harness for open-weight models in regulated, restricted-network environments

</div>

## Overview

Anvil is a command-line program, one binary, that runs on a developer's 64-bit Windows machine. It lets a language model read, edit and test the code in one project folder, under rules an administrator sets in one policy file.

- **It is** a harness around models the organization hosts. It sends requests only to the addresses the policy gives: one self-hosted OpenAI-compatible server, or the deployments of one Microsoft Foundry resource.
- **It can use two models.** A stronger model writes the plan and a cheaper one builds it.
- **It is not** a model, a server or a service. It has no account, no background process, no usage reporting and no self-update, and it does not run unattended.
- It holds no certification and has had no independent security assessment.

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

The developer types a request. The model reads the project with read-only tools and writes a plan. The developer approves it, sends it back or rejects it. Then the model builds: it changes project files and runs the commands the policy lists, and by default each change and each command asks the developer first. Every event is written to the session's log as it happens.

<table>
  <tr>
    <td width="50%"><img src="assets/screens/startup.svg" alt="The startup screen"><br><b>Start.</b> The policy in force.</td>
    <td width="50%"><img src="assets/screens/plan-approval.svg" alt="A plan waiting for approval"><br><b>Plan.</b> Nothing is built until a person answers.</td>
  </tr>
  <tr>
    <td width="50%"><img src="assets/screens/build-diff.svg" alt="A build with the diff of a change"><br><b>Build.</b> Each change is shown as a diff.</td>
    <td width="50%"><img src="assets/screens/command-permission.svg" alt="The permission prompt for a command"><br><b>Commands.</b> Shown in full before they run.</td>
  </tr>
</table>

The pictures are drawn by Anvil's own UI code from a made-up session.

## Why it is safe

Anvil assumes the model can be wrong or manipulated and a cloned repository can be hostile, so each limit is enforced by Anvil's own code. The identifiers name the claim in [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md), next to the test that checks it. [SECURITY.md](SECURITY.md) has every control.

- **Policy (POL-4).** `anvil run` does not start without the policy file, or with one that a user outside the Administrators group can change.
- **Network (NET-1).** A request to a host or port other than the policy's is refused before the client connects. Certificates are always verified.
- **Approval (POL-9).** Nothing is built before a person approves the plan. No flag, environment variable, repository file or policy value skips that.
- **Files (FS-1, FS-3).** File tools open only paths inside the project, and refuse key and credential files there too.
- **Commands (SH-2).** A program runs only when the policy lists it, and is started directly, with no shell.
- **Secrets (LOG-12).** Known secret shapes are removed from what goes to the model and from the log.
- **Repositories (REPO-1).** Nothing in a cloned repository configures Anvil, adds a command or approves anything.
- **Log (LOG-1).** Each line carries the hash of the line before, so an edited, removed or reordered line is detected.

What Anvil does not do:

- **It does not sandbox the programs it starts.** An allowed program, such as a test runner, runs code the model wrote, with the developer's rights. It can read and write outside the project and use the network.
- **It does not keep data from the model endpoint.** Everything a session reads is sent there. Redaction catches known secret shapes, not every password and not customer data.
- **It does not prevent prompt injection.** The approvals, the file boundary and the command list bound the damage.
- **It does not bind a local administrator**, who can change the policy. The policy's SHA-256 is in every log, so a change is visible.

The full list is in [SECURITY.md](SECURITY.md), "What Anvil cannot do". Anvil claims compliance with no standard; [docs/CONTROLS.md](docs/CONTROLS.md) names the NIST controls its features support.

## Install and use

1. Download `anvil-x86_64-pc-windows-msvc.exe` from the release page and verify it against `SHA256SUMS` and its build provenance.
2. Copy it as `anvil.exe` into a folder users can read and not write, and put that folder on `PATH`.
3. In an elevated terminal, run `anvil setup`. It writes and installs the policy. For Microsoft Foundry, start from [policy.foundry.example.toml](policy.foundry.example.toml).
4. Run `anvil check` on a developer's machine. It gives a fix for each failed row.

[docs/SETUP.md](docs/SETUP.md) has each step in full. A developer then works in a project folder:

```powershell
cd C:\src\some-project
anvil run "add a --json flag to the list command"
```

`/undo` takes back the changes the last task made through Anvil's file tools, and `anvil check --log <file or folder>` verifies session logs. [docs/USAGE.md](docs/USAGE.md) covers the session and its keys.

## Documentation

| document | reader | what it holds |
|---|---|---|
| [SECURITY.md](SECURITY.md) | security reviewer | What Anvil does, why that is safe, what it cannot do, how to report a vulnerability. |
| [docs/SETUP.md](docs/SETUP.md) | administrator | Verifying a release, `anvil setup`, every policy key, the log folder. |
| [docs/USAGE.md](docs/USAGE.md) | developer | A session, approvals, keys, scrolling and copying, `anvil check`. |
| [docs/LOG_FORMAT.md](docs/LOG_FORMAT.md) | log reviewer | Every line of the session log, how to verify it, instructions for a reviewing model. |
| [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md) | security reviewer | Assets, trust boundaries, actors, mitigations and residual risk. |
| [docs/CONTROLS.md](docs/CONTROLS.md) | compliance | The NIST SP 800-53 and SP 800-171 controls Anvil's features support. |
| [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md) | assessor | Every security claim next to the test that checks it. |
| [docs/CODE_MAP.md](docs/CODE_MAP.md) | engineer | Every module with the rule it enforces and its tests, then a reading order through the code. |
| [docs/FOUNDRY_CHECKLIST.md](docs/FOUNDRY_CHECKLIST.md) | administrator | The manual test of a first Microsoft Foundry installation. |
| [ROADMAP.md](ROADMAP.md) | everyone | What Anvil does not do yet and may do later. |
| [CHANGELOG.md](CHANGELOG.md) | everyone | What changed in each version. |

Anvil is a Rust workspace; [CLAUDE.md](CLAUDE.md) holds the conventions, and `just check` runs formatting, clippy and the tests. License: MIT or Apache-2.0, at your option ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
