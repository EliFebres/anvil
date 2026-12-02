<div align="center">

![Anvil](assets/anvil-banner.png)

# A coding agent harness for open-weight models in regulated, restricted-network environments

</div>

## Overview

Anvil is a command-line program, one binary, that runs on the developer's machine. It gives a language model tools to read, edit and test code, under rules the organization sets in one policy file. It does not host or run a model: it sends requests to the one model endpoint the policy names, usually a self-hosted OpenAI-compatible server, and to no other address. It has no server, no account, no usage upload and no self-update. Without a policy file it does not start. It holds no certification and has had no independent security assessment.

Anvil runs on 64-bit Windows. Linux and macOS are not supported in this version.

## How it works

```mermaid
flowchart LR
    dev([Developer]) -- task, approvals --> anvil
    subgraph machine [Developer machine]
        anvil["Anvil<br/>policy, permission prompts,<br/>file boundary, redaction, session log"]
        files[(Project files)]
        anvil -- "read, edit, run commands" --> files
    end
    anvil -- "HTTPS to the policy's host:port only" --> model["Model endpoint<br/>hosted by the organization"]
```

In text: Anvil reads and changes project files and runs commands on the developer's machine, within the policy and the developer's answers to permission prompts. Anvil's own requests go only over HTTPS to the `host:port` of the model endpoint the policy names. Commands it runs are not covered. Every session writes a local log.

A task (`anvil run "<task>"`) runs through three steps, in a terminal:

1. **Plan.** The model reads the project and writes a plan.
2. **Approve.** A person approves the plan or sends it back. Nothing is built before that, and nothing approves a plan in advance.
3. **Build.** The model edits files; each file change and each command asks a person first.

## Why it is safe, and where it stops

Each control is enforced in code and proven by tests CI runs; the IDs refer to [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md), and [SECURITY.md](SECURITY.md) explains each.

| control | what it does | proof |
|---|---|---|
| One network address | Requests go only to the `host:port` of the policy's model endpoint, over HTTPS except to loopback, without redirects, through one HTTP client. | NET-1 to NET-3, NET-7: `a_host_or_port_other_than_the_endpoint_is_refused_before_any_connection` |
| No phoning home | The binary has three commands, `run`, `setup` and `check`; none updates Anvil, reports usage or posts anywhere. | NET-11: `the_subcommands_are_run_setup_and_check_and_nothing_else` |
| Key handling | The key comes from one environment variable the policy names, goes only to the endpoint and is redacted from errors; child programs get none. | NET-4, KEY-1, KEY-2, KEY-4: `a_child_process_that_prints_its_environment_shows_no_key` |
| Policy | One administrator-owned file at a fixed path sets every limit. It is required: without it, or with a file anyone else can change, Anvil does not start. | POL-1 to POL-4: `a_missing_policy_is_an_error_that_says_what_to_do` |
| File boundary | File tools stay inside the project, refuse credential and key files, and never write the policy file or the log folder. | FS-1, FS-3, FS-5: `secret_paths_are_refused_inside_the_workspace_and_skipped_by_searches` |
| Approvals | Every plan, every file change and every command asks a person. | POL-9, PERM-6: `every_write_edit_and_shell_call_asks_and_a_no_changes_nothing` |
| Commands | Commands are off unless the policy lists them; a command must start with exactly a listed pattern's words, and its program starts as an argument list, without a shell (a batch file the policy names runs through `cmd.exe`). | SH-1, SH-2, SH-4: `allowlist_mode_starts_the_program_without_a_shell` |
| Repositories | Nothing in a cloned repository changes what Anvil does; its instruction file is read as untrusted data. | REPO-1, RED-8: `a_hostile_repository_changes_nothing` |
| Redaction | Known secret shapes in tool output are removed before reaching the model; output is marked untrusted. | RED-1, RED-6: `a_secret_in_a_file_or_the_task_does_not_reach_the_provider` |
| Data kept on disk | Anvil writes the session log and nothing else: nothing into the project besides approved changes, nothing into the user's profile. | DATA-1: `a_session_writes_only_the_files_it_was_asked_to_and_its_log` |
| Session log | Every session writes a hash-chained log, a line for each event, with requests, plans and tool arguments in full after redaction, and stops when a line cannot be written. [docs/LOG_FORMAT.md](docs/LOG_FORMAT.md) describes it. | LOG-1, LOG-5, LOG-12: `the_chain_detects_an_edit_a_removal_and_a_reorder_at_the_right_line` |
| Release integrity | Tagged, locked release builds ship checksums, an SBOM and build provenance. | SUP-3, SUP-4: `release_publishes_checksums_an_sbom_vendored_source_and_provenance` |

[docs/CONTROLS.md](docs/CONTROLS.md) maps these to the NIST controls they support; Anvil claims compliance with no standard.

### What Anvil does not do

- **It does not sandbox approved commands.** An approved command runs with the developer's rights and reaches any file or host they can. There is no isolation beneath an allowed program; `[shell] mode = "off"` is the boundary.
- **It does not keep data from the model endpoint.** Everything a session reads is sent there; redaction catches known key shapes, not passwords or customer data.
- **It does not prevent prompt injection.** The markers reduce it; the approvals, the file boundary and the command list limit what follows.
- **It does not sign binaries** with a publisher certificate, store keys in an operating system credential store, or tie log records to a single sign-on identity.
- **It cannot detect a log cut at the end or rewritten whole**; a log folder the developer can add to but not change, collected by the organization, covers that.

Full list: SECURITY.md, "What Anvil cannot do"; also [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md).

## Quick start for a developer

An administrator installs the policy first ([docs/SETUP.md](docs/SETUP.md)). Then, with a verified release or a build of your own:

```powershell
cargo build --release --locked                             # target\release\anvil.exe
$env:ANVIL_API_KEY = "..."                                 # the variable the policy names, if it names one
anvil check                                                # the policy, the endpoint, the model, the key, the log folder
cd C:\src\some-project; anvil run "add a --json flag to the list command"
```

The key comes from the one environment variable the policy names, never a file. [docs/USAGE.md](docs/USAGE.md) covers the session, its keys and `anvil check`.

## For administrators

The policy file is `C:\ProgramData\anvil\policy.toml`. If it is missing, or anyone but an administrator can change it, Anvil refuses to start and says why. An example, shortened from [policy.example.toml](policy.example.toml):

```toml
version = 2

[model]
endpoint = "https://models.internal.example/v1"
name = "qwen3-coder-next"
context_window = 65536
api_key_env = "ANVIL_API_KEY"

[logs]
dir = 'C:\ProgramData\anvil\logs'

[shell]
mode = "allowlist"
allow = ["git status *", "git diff *", "python -m pytest *"]
```

The endpoint is the only address Anvil contacts. Keys left out take the restrictive default: no commands, and a question before every file change. An allowed program such as `python -m pytest` still runs project code, with the developer's rights.

- `anvil setup` asks for each value, shows the finished file and installs it or prints the commands that do; editing the example by hand gives the same result.
- `anvil check <file>` validates a draft policy and says in plain sentences what it allows.
- Verify a release by comparing `(Get-FileHash <file> -Algorithm SHA256).Hash` with its line in `SHA256SUMS`, and with `gh attestation verify <file> --repo EliFebres/anvil`.
- Each session writes one log file under the policy's `[logs] dir`; `anvil check --log <file or folder>` verifies its hash chain.

[docs/SETUP.md](docs/SETUP.md) has every key and how to install the policy. Report a vulnerability privately as SECURITY.md describes.

## Documentation

| document | what it holds |
|---|---|
| [SECURITY.md](SECURITY.md) | What Anvil does, why that is safe, what it cannot protect against, how to report a vulnerability. |
| [docs/SECURITY_TESTS.md](docs/SECURITY_TESTS.md) | Every security claim next to the test that proves it. |
| [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md) | Assets, trust boundaries, actors, and the OWASP Top 10 for Agentic Applications mapped to mitigations. |
| [docs/CONTROLS.md](docs/CONTROLS.md) | Which NIST SP 800-53 and SP 800-171 controls Anvil's features support, with the test for each. |
| [docs/SETUP.md](docs/SETUP.md) | Verifying a release, `anvil setup`, every policy key, the commands Anvil may run, the log folder. |
| [docs/CODE_TOUR.md](docs/CODE_TOUR.md) | A reading order through the security code, with a test to run at each stop. |
| [docs/USAGE.md](docs/USAGE.md) | Running a session, approvals, keys, scrolling and copying, `anvil check`. |
| [CHANGELOG.md](CHANGELOG.md) | What changed in each version. |

## Development

Anvil is a Rust workspace; [CLAUDE.md](CLAUDE.md) holds the conventions. `just check` runs formatting, clippy and tests, as CI does on Windows.

## License

MIT or Apache-2.0, at your option: see [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).
