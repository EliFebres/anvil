# Changelog

All notable changes to anvil are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The release
workflow publishes the section of the tagged version as the release notes.

## [0.3.0] - 2026-12-07

Anvil runs against Microsoft Foundry with Entra ID sign-in, plans with one
model and builds with another, and closes gaps a security review finds first.
The policy stays `version = 2`; every 0.2.1 policy still parses and every
0.2.1 log still verifies.

### Added

- **Microsoft Foundry.** `[model] provider = "azure-foundry"` with a
  `resource` name. Anvil builds the two addresses from the name
  (`<resource>.openai.azure.com` and `<resource>.services.ai.azure.com`) and
  allows only the ones a configured model uses. A resource name that could
  point at another host is refused. `policy.foundry.example.toml` is a
  complete Foundry policy.
- **Entra ID sign-in.** `[model] auth = "entra"` takes an access token from
  the Azure CLI (`az login`), with fixed arguments and a fixed program path.
  The token stays in memory, is replaced before it expires, goes only to the
  policy's addresses and is redacted by value. No key is stored.
- **Corporate certificate authorities.** `[model] extra_roots` trusts the
  authorities of one PEM file in addition to the Windows certificate store.
  `ca_bundle` keeps its meaning (only these authorities). No option turns
  certificate verification off, and a source scan fails the build on one.
- **The Anthropic Messages protocol**, for Claude deployments on Foundry,
  behind the same provider trait as the OpenAI-compatible protocol.
- **A planner and an executor.** `[model.planner]` and `[model.executor]`
  name two deployments. The planner writes the plan with read tools only; the
  executor builds from the approved plan, word for word, and the files it
  names. A policy with one model works as before.
- **Escalation with a person's approval.** After two failed tool calls in a
  row on a step, or two failed test runs in a row, the build pauses and a
  person chooses: keep going, the planner for this step, or stop. The log
  writes an `escalation` line.
- **Log fields.** `session_start` holds `windows_user` (`DOMAIN\user`) and
  both models; `model_request` holds the deployment, its `role` and its
  tokens; `tool_call` holds the `model` that made the call. All are optional,
  so earlier logs verify unchanged.
- **Flag rules.** A flag that runs code written on the command line
  (`python -c`, `node -e` and the like) is refused at run time, also under a
  pattern that ends in `*`. `[[shell.rules]]` adds refused flags for one
  program or lifts a built-in one, and `anvil check` notes each lift.
- **A Job Object.** Anvil joins a kill-on-close Windows Job Object at start,
  so every program it started ends when Anvil exits or is ended. Command
  time limits are unchanged.
- **A fake model server for tests.** Whole sessions run offline against a
  local server that replays scripted turns in both API shapes, through the
  real providers and the one HTTP client.
- `docs/CODE_MAP.md`, `docs/FOUNDRY_CHECKLIST.md` and `ROADMAP.md`.
- `anvil setup` asks first whether the models run on a server the
  organization hosts or in Microsoft Foundry, and for Foundry asks for the
  resource, the sign-in and the deployments.
- Pictures of a session in `README.md`, drawn by the UI's own code and held
  to it by a test.
- `list_dir` takes a `depth`: with 2 or more it shows the folders below each
  folder, indented, with the number of files in each, under the same rules as
  `glob`. One call shows the layout of a large project.

### Changed

- **Two edit tools.** `replace_lines` replaces a range of lines only when the
  call quotes their current text exactly; a mismatch changes nothing and
  returns the current lines. `write_file` creates files and replaces only
  short ones whole. `edit_file` is gone; logs name the new tool.
- **The token limit ends the session.** At `[limits] session_tokens`, counted
  across both models, the running call finishes, the task ends and the log
  closes with the reason `token_limit`. The session used to stay open with
  failing requests.
- **Denied paths are matched under every name.** `list_dir` and `glob` match
  `[files] deny` and the secret list against the resolved path as well as the
  listed one.
- Every tool schema refuses unknown arguments.
- The outline joins a declaration that wraps over several lines into one
  line, and the longest signature shown is 120 characters, up from 80.
- The plan prompt tells the model to call `outline` on a file or folder it
  does not know before it reads.
- The plan prompt tells the model to call `list_dir` with `depth` 3 in a
  project it does not know, and `docs/USAGE.md` says how to use a Python
  virtual environment with Anvil.
- `glob`, `grep`, a folder `outline` and the `list_dir` tree do not enter
  dependency and build output folders (`node_modules`, `.venv`, `target` and
  the like) unless the call's `path` points into one, also when `.gitignore`
  does not name them. `read_file` reads a file there by its path.
- The note on a command that reached its time limit says that a program
  which does not exit by itself, such as a dev server or a file watcher,
  always ends this way.
- `docs/CODE_MAP.md` replaces `docs/CODE_TOUR.md`.

### Removed

- Code nothing used: the fake provider's script-file loader,
  `Conversation::from_messages`, `DenyList::is_empty`, and the tokio `signal`
  and insta `filters` features.

### Dependencies

- `win32job` 2.1, for the Job Object without `unsafe` in the workspace.

## [0.2.1] - 2026-12-02

Anvil is reduced to what a security team can read in full: one policy file,
one model endpoint, one loop (plan, approve, build), three commands and one
log file for each session, on Windows only. The workspace is three crates:
`anvil-types`, `anvil-core` and `anvil-cli`.

### Breaking changes

- **Windows only.** Anvil builds and runs on 64-bit Windows
  (`x86_64-pc-windows-msvc`). The Linux and macOS builds are gone, every crate
  refuses to compile for another target, and the release publishes one binary.
- **The policy is required and its format changed.** Anvil reads
  `C:\ProgramData\anvil\policy.toml` and does not start without it. The file
  is `version = 2`: `[model]`, `[logs]`, `[approvals]`, `[shell]`, `[files]`,
  `[limits]` and `[redaction]`. A version 1 file is refused with a message
  that points to `docs/SETUP.md`; write a new file with `anvil setup` or from
  `policy.example.toml`.
- **User and project configuration are gone.** `~/.anvil/config.toml`,
  `--profile`, a repository's `.anvil/config.toml` and
  `.anvil/permissions.toml`, `~/.anvil/.env` and `~/.anvil/trust.toml` are not
  read. The policy is the only configuration, and the API key comes from the
  one environment variable the policy names.
- **All but three commands are gone.** The binary has `anvil run`,
  `anvil setup` and `anvil check`. `anvil run` needs a terminal and a person;
  `--yes`, `--plain` and every other way to run unattended are gone.

### Removed

- The commands `build`, `chat`, `resume`, `sessions`, `purge`, `trust`,
  `policy`, `config`, `doctor`, `scan-keys`, `skill`, `compat`, `audit`,
  `mcp`, `rules`, `new`, `template`, `stats` and `status`.
- Everything a repository or a user could extend Anvil with: hooks, skills,
  custom commands, agents and subagents, MCP servers, project trust, saved
  permission rules and the shipped profiles and example policies.
- The crates `anvil-compat`, `anvil-memory`, `anvil-audit` and `anvil-tui`,
  with cross-project memory, coding-style rules, project templates and usage
  statistics.
- The Anthropic protocol adapter and the planner, worker, reviewer and
  summarizer roles. One OpenAI-compatible model does everything.
- The review and verify phases of the loop, and escalation between models.
- The shell tool's `ask` mode and the container executor. Commands are `off`
  or an allowlist.
- Session transcripts, session status files, resuming a session, and every
  file Anvil kept in the user's profile.
- The line renderer for scripts, and the `tracing` log sinks.
- `docs/ADMIN_GUIDE.md`, `docs/DEPLOYMENT.md`, `docs/DECISIONS.md`,
  `docs/ROADMAP.md`, `docs/PILOT_SCOPE.md` and `docs/HARDENING_REPORT.md`.

### Added

- The loop is plan, approve, build for every request. While the plan is
  written the model has the read tools only. The plan names its files and
  commands, and nothing is built until a person approves it.
- `[approvals] edits` and `commands`: `each` asks before every file change or
  command; `plan` lets an approved plan cover the files and the exact commands
  it named. A person may approve one file or one exact command for the rest of
  a task.
- Command confinement under the allowlist: a command must start with exactly a
  pattern's words; a pattern must spell out the subcommand of a package
  manager, build tool or interpreter; shells, script hosts, installers and
  network clients cannot be listed; every argument is checked like a file tool
  path; a program inside the project never starts; a batch file starts only
  when a pattern names it.
- The whole process tree of a command is ended at its time limit or on cancel.
- A check after each command: the files it created, changed or deleted in the
  project are reported, apart from ignored files, dependency and build output
  folders and files over 8 MiB whose size and time did not change. A change
  the plan did not name is marked, and a change to a secret file, a git
  directory, the policy file or the log folder, wherever it lies, stops the
  task until a person answers.
- `/undo` takes back what the last task changed through the file tools, and
  steps back through earlier tasks of the session.
- `delete_file`, and `[model] tool_calls = "text"` for a model whose server
  does not parse tool calls.
- The session log: one hash-chained file for each session under the policy's
  `[logs] dir`, a line for each event, described in `docs/LOG_FORMAT.md`.
  It replaces the audit log, the transcripts and the usage records.
- `anvil setup`, a wizard that writes the policy and, from an elevated
  terminal, installs it. It replaces the earlier setup and `config init`.
- `anvil check`, which reports on the installed policy, validates a draft
  (`anvil check <file>`) and verifies logs (`anvil check --log`). It replaces
  `doctor`, `policy check` and `audit verify`.
- The full-screen interface asks the terminal for the mouse, so the wheel
  scrolls the session, as PageUp, PageDown, Home and End do. New output does
  not move the view while earlier text is read, and F2 hands the mouse back to
  the terminal for selecting text.
- A finish summary after each task.

### Changed

- The one allowed network address is the `host:port` of the policy's
  `[model] endpoint`; there is no separate list of hosts.
- A path is judged by its spelling before the file system is asked, so a UNC,
  WebDAV or device path makes Windows contact nothing. The file boundary also
  refuses reserved device names and unresolved 8.3 short names.
- `[files] deny` patterns follow `.gitignore` matching.
- Redaction gains GitHub, GitLab, Slack and Stripe tokens, the password in a
  URL and UTF-16 text, and covers every text written to the log.
- Anvil reads its environment in one module: the key variable, `USERNAME`,
  `COMPUTERNAME` and `NO_COLOR` by name, and every variable once so that the
  redactor can remove the values of secret-looking ones. A program Anvil
  starts receives one fixed list of variables, `PATH` among them.
- `anvil run` asks the console whether it is a terminal, so a pipe that is
  only named like a pseudo terminal is refused.
- Pull requests target `testing`; CI runs on Windows.

### Documentation

- README.md, SECURITY.md and the documents under `docs/` are rewritten for the
  smaller product. `docs/SETUP.md` replaces the administrator guide, and
  `docs/LOG_FORMAT.md` is new.

## [0.2.0] - 2026-11-20

Anvil is a coding agent harness for open-weight models in regulated,
restricted-network environments. This release reworks it for review by an IT
security team: what the agent may read, run, send and store on the developer's
machine, who controls those limits, and what record is left behind.

### Removed

- `anvil update` (self-update), its `[update]` configuration and the release
  lookup behind it. A newer binary comes from whoever distributes anvil.
- Everything that served the separate repository that consumed the ticket
  schema: `anvil ticket` and its
  subcommands, the `/ticket` chat command, ticket drafting, the ticket queue
  and its git push, the Ticket schema and its `--schema` binary, and the
  `[tickets]` configuration.
- Webhook notifications (`[notify]`).
- The herdr terminal multiplexer integration (`[integrations]`).
- Learning rules from the owner's edits to files anvil wrote
  (`anvil memory learn` and the session-start step that ran it).
- Installing skills from a remote URL; `anvil skill add` takes a local
  directory only.
- Migration from the program's previous name and directories.
- Loading a project's `.env` file. Keys come from the real environment and
  `~/.anvil/.env` only.
- Hosted API providers as setup defaults. `anvil setup` and
  `anvil config init` write one self-hosted OpenAI-compatible endpoint; the
  Anthropic and OpenAI protocol adapters remain and hosted providers are a
  documented option.

### Added

- A managed policy file at a fixed system path that the user, the project,
  profiles, environment variables and flags cannot override.
- Confinement of anvil's own tools: a workspace boundary for every file tool,
  a deny list for secret paths, a scrubbed environment for every program anvil
  starts, and stricter shell modes.
- One HTTP client for the whole workspace, with redirects off and an egress
  allowlist.
- `anvil setup --endpoint <url>` for a single self-hosted model server.

### Changed

- Repositories are now named in anvil's records by `<slug>-<12 hex digits>`,
  the hex being the start of the SHA-256 of the repository's canonical path,
  so `/w/my-app`, `/w/my_app` and `/w/my/app` no longer share one name. This
  names the folder under a policy's `transcript_dir`, the file under
  `~/.anvil/permissions/` and the key in `~/.anvil/trust.toml`. Trust
  decisions and saved `always` rules recorded under the old names stop
  applying: anvil asks again, and sessions already under `transcript_dir`
  stay in their old folders.
- MCP tool listings are approved together with the server's definition, and
  the digest covers every tool annotation, so earlier approvals no longer
  match and the next listing is recorded again. The MCP tool cache is gone.

### Fixed

- `edit_file` matches across line endings: an `old` text copied from
  `read_file` now edits a CRLF file, and the file keeps its own endings and
  byte order mark. Only line endings are ignored; indentation must still
  match. A miss now shows the closest region of the file or names a white
  space difference, within a fixed size limit.
- `write_file` keeps CRLF when it replaces an all-CRLF file with LF-only
  content, so a rewrite no longer becomes a whole-file diff.
- File tool argument errors name the argument, what was wrong and what is
  accepted.
- The system prompt and the shell tool's description state the operating
  system, the path separator and how the shell tool starts commands, taken
  from the configuration and the shell mode.
- The full-screen UI no longer shows nameless `cancelled tool` rows when a
  tool's result arrives before its start event.

### Release and supply chain

- Releases are cut from a version tag (`v*`) only, no longer from every push
  to `main`, and are built with `--locked`.
- Each release publishes `SHA256SUMS`, a CycloneDX SBOM, a source archive with
  vendored dependencies for offline builds, and GitHub artifact attestations
  (SLSA build provenance) for every asset.
- A macOS build for Apple silicon (`aarch64-apple-darwin`).
- Every GitHub Action is pinned to a full commit SHA, and a test fails on an
  unpinned one.
- `cargo deny check` in CI: RustSec advisories, a license allowlist, a ban on
  `openssl-sys`, `openssl` and `native-tls`, and crates.io as the only source.
- Dependabot for Cargo and GitHub Actions, and a `CODEOWNERS` file.
- The workspace crates are marked `publish = false`.

### Documentation

- README.md and SECURITY.md rewritten for an IT security and platform team:
  the security posture as a table of control, enforcement point and test, and
  how to report a vulnerability privately.
- New: `docs/SECURITY_TESTS.md` (every security claim and the test that
  proves it, checked by a test), `docs/THREAT_MODEL.md` (with the OWASP Top 10
  for Agentic Applications 2026 mapping), `docs/CONTROLS.md` (NIST SP 800-53
  Rev. 5 and SP 800-171 Rev. 3), `docs/DEPLOYMENT.md` and `docs/USAGE.md`.
  `docs/ADMIN_GUIDE.md` gains release verification, air-gapped installation
  and manual upgrades, and a test keeps its key table equal to the policy
  schema. `docs/enterprise/` is folded into these; the pilot scope template is
  now `docs/PILOT_SCOPE.md`.

## [0.1.0]

The first version, released continuously from `main` under date tags.
