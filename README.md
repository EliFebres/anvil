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

Anvil assumes the model can be wrong or manipulated and a cloned repository can be hostile, so each limit below is enforced by Anvil's own code and not left to the model. Each row names its claim in [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md) and one test that checks it; [SECURITY.md](SECURITY.md) has the full table. Tests show behavior in the cases they cover. Nobody independent has assessed Anvil.

| control | what Anvil enforces | test |
|---|---|---|
| Required policy | Without a policy file at the path fixed in the binary, `anvil run` does not start; a policy file that anyone outside the Windows Administrators group or SYSTEM can change is refused. | POL-4: `anvil_does_not_start_without_a_policy_file` |
| Network addresses from the policy | A request to any host or port other than the policy's is refused before the client connects. With Microsoft Foundry the addresses are built from the resource name, and only the routes a configured model uses are allowed. | NET-1: `a_host_or_port_other_than_the_endpoint_is_refused_before_any_connection` |
| Certificates | Server certificates are always verified, against the Windows certificate store and, when the policy names one, one extra PEM file. No setting turns verification off. | NET-13: `no_code_turns_certificate_verification_off` |
| Sign-in | With Entra ID sign-in there is no stored key: the token comes from the Azure CLI, stays in memory, goes only to the policy's addresses and is redacted from the log. | KEY-5: `a_token_is_fetched_once_with_the_fixed_arguments_and_reused` |
| Plan first | While a plan is written, a tool that changes a file or runs a command cannot execute, whatever the model sends. | PERM-7: `during_planning_no_write_tool_or_command_executes_whatever_the_model_sends` |
| A person approves | Nothing is built before a person approves the plan, and no flag, environment variable, repository file or policy value skips that. | POL-9: `nothing_is_built_before_the_plan_is_approved` |
| Two models | The planner has read tools only while it plans. When the build is stuck, it takes one step only on a person's answer, and still asks before each change. | MODEL-3: `a_planner_that_was_handed_a_step_still_needs_approval_for_each_change` |
| Token limit | A session ends when it has used the tokens the policy gives it, counted across both models. | POL-10: `the_token_limit_counts_both_models_and_ends_the_session` |
| File boundary | File tools open only paths inside the project, and never write the policy file or the log folder. | FS-1: `file_tools_refuse_paths_outside_the_workspace_reads_included` |
| Secret files | Key and credential files are refused inside the project too, and searches skip them. | FS-3: `secret_paths_are_refused_inside_the_workspace_and_skipped_by_searches` |
| Commands | No command runs unless the policy turns commands on and lists the program with its leading arguments. A listed program is started directly, with no shell; a batch file runs only when the policy names that file. | SH-2: `a_program_not_on_the_allowlist_does_not_start` |
| Check after each command | After a command ends, the files it created, changed or deleted in the project are reported, except ignored files, dependency and build output folders, and files over 8 MiB whose size and time did not change. A change to a secret file or a git directory is found in those places too, and stops the task until the developer decides. | SH-10: `a_command_that_changes_a_secret_file_or_the_git_directory_stops_the_task` |
| Keys | The API key goes only to the endpoint, and a command Anvil starts does not see it. | KEY-4: `a_child_process_that_prints_its_environment_shows_no_key` |
| Started programs end | Every program Anvil starts is in a Windows Job Object that ends it when Anvil exits or is ended. | SH-18: `a_started_program_ends_when_anvil_is_ended_from_outside` |
| Redaction | Known secret shapes are removed from what Anvil sends to the model and from the log. | LOG-12: `a_secret_in_any_position_reaches_neither_the_log_nor_a_model_request` |
| Repositories | Nothing in a cloned repository configures Anvil, adds a command or approves anything. | REPO-1: `a_hostile_repository_changes_nothing` |
| Undo | `/undo` restores what a task changed through the file tools, byte for byte; the model cannot call it. Changes a command made are listed, not restored. | UNDO-1: `undo_restores_a_changed_file_byte_for_byte_with_its_line_endings` |
| Session log | Each line carries the hash of the line before, so an edited, removed or reordered line is detected; a line that cannot be written stops the session. | LOG-1: `the_chain_detects_an_edit_a_removal_and_a_reorder_at_the_right_line` |
| Release integrity | Releases are built from a version tag with locked dependencies; the workflow writes checksums, an SBOM and build provenance. | SUP-4: `release_publishes_checksums_an_sbom_vendored_source_and_provenance` |

### What Anvil does not do

- **It does not sandbox the programs it starts.** An allowed program, such as a test runner, runs code the model wrote, with the developer's rights. It can read and write outside the project and use the network, and Anvil cannot see what it does outside the project. The checks on a command judge its words: inline code and flags that point outside the project are refused, and every started program ends when Anvil ends, but none of that confines a program while it runs. A policy with `[shell] mode = "off"` runs no commands.
- **It does not keep data from the model endpoint.** Everything a session reads is sent there. Redaction catches known secret shapes, not every password and not customer data.
- **It does not prevent prompt injection.** Marking content as data lowers the risk; the approvals, the file boundary and the command list bound the damage.
- **It does not bind a local administrator.** A developer who is an administrator on the machine can change the policy. The policy's SHA-256 is in every log, so a change is visible.
- **It has no publisher code-signing certificate**, does not verify who the user is, and does not keep the key in a credential store. Release files carry checksums and a build provenance attestation instead.
- **It cannot prove a log was not cut short or rewritten whole.** Keeping logs in a folder where users can add files but not change or delete them is the defense; [docs/SETUP.md](docs/SETUP.md) shows the permissions.

The full list is in [SECURITY.md](SECURITY.md), "What Anvil cannot do". [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md) has the threats and [docs/CONTROLS.md](docs/CONTROLS.md) the NIST controls these features support. Anvil claims compliance with no standard.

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

The pictures are drawn by Anvil's own UI code from a made-up session, and a test fails when one of them differs from what the UI draws.

**Start.** The startup screen states the policy in force: where requests go, the model, how changes and commands are approved, and where this session's log is written.

![The startup screen](assets/screens/startup.svg)

**Plan.** The model has read the project with read-only tools and written a plan that names every file and command. Nothing is built until a person answers.

![A plan waiting for approval](assets/screens/plan-approval.svg)

**Build.** Each change to a file is shown as a diff.

![A build with the diff of a change](assets/screens/build-diff.svg)

**Commands.** A command is shown in full before it runs, and the prompt says what each answer covers.

![The permission prompt for a command](assets/screens/command-permission.svg)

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
