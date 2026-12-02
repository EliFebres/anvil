# Code tour: the security code, in reading order

A reading order for someone learning Anvil's security code. It follows the order a session meets each control: the policy first, then the one place it turns into behaviour, then the checks every request and tool call passes, then the log. Each stop names the file, says what it does, names the one function to read first, and gives a test to run to see it work. Paths are relative to the repository root.

Run a test with `cargo test -p <crate> <test name>`; the crate is the folder after `crates/`. Every test named here is also listed in [SECURITY_TESTS.md](SECURITY_TESTS.md) against the claim it proves. There are three crates: `anvil-types` depends on neither of the others, `anvil-core` depends on `anvil-types`, and `anvil-cli`, the binary, depends on both.

## 1. The policy file

**`crates/anvil-types/src/policy/mod.rs`, `crates/anvil-types/src/policy/ownership.rs`**

The policy's schema, its validation and its loading. `system_path` returns one literal path, `C:\ProgramData\anvil\policy.toml`, so nothing a user controls can move the file. `load_checked` returns a policy or an error that stops Anvil: a missing file, unsafe ownership, an unreadable file, an unknown key, another version or a broken rule. `ownership::check` requires that only Administrators, SYSTEM or TrustedInstaller own the file and its folder or hold write rights on them, read as SDDL. `Policy::summary` says in plain sentences what a policy allows.

- Read: `load_checked`, then `parse` and `ownership::check`.
- Run: `cargo test -p anvil-types an_unknown_key_anywhere_is_an_error_that_names_it`

## 2. One place where the policy shapes a session

**`crates/anvil-cli/src/main.rs`, `crates/anvil-cli/src/wiring.rs`**

`main.rs` loads the policy from the system path before anything else, through `load_policy`, which first checks who can change the file. `anvil check` reads the same file, or a draft, through `policy::load` to report on it. `Wiring::new` then builds everything a session uses from the policy and the project folder and nothing else: the one allowed address, the redactor, the paths the file tools refuse or never write, the commands the `shell` tool may start and the token budget. No file in the project is read here.

- Read: `Wiring::new`, then `Wiring::registry`.
- Run: `cargo test -p anvil-cli a_hostile_repository_changes_nothing`

## 3. The one way out of the process

**`crates/anvil-core/src/net.rs`**

The only module that builds an HTTP client. `Egress::from_model` takes the policy's `[model]` table and allows exactly one `host:port`. `http_client` turns redirects off and applies the policy's CA bundle, client certificate and proxy, and hands out an `HttpClient` that never exposes the client inside. `HttpRequest::send` runs `Egress::check` on the final URL before any connection and only then adds the key, and only when the request's `host:port` matches the one the key belongs to. `crates/anvil-core/tests/one_http_client.rs` and `clippy.toml` keep every other crate and module from building a client.

- Read: `HttpRequest::send`, then `Egress::check`.
- Run: `cargo test -p anvil-core a_host_or_port_other_than_the_endpoint_is_refused_before_any_connection`

## 4. Asking a person

**`crates/anvil-core/src/tools/mod.rs`, `crates/anvil-core/src/tools/permissions.rs`**

Every tool call goes through `PhaseTools::execute`, the view `ToolRegistry::phase` gives of one phase: while a plan is written it has the read tools only, so a tool that changes a file or runs a command cannot be found there. `ToolRegistry::decide` then decides the call and ends in one `Decision`: a tool's own refusal comes first (the file boundary, the shell allowlist), a tool that only reads runs, the approved plan covers what it named when the policy's `[approvals]` say `plan`, and every other call asks a person unless they approved that one file or that exact command for the rest of the task. `TaskApprovals` holds those answers in memory until the task ends. The decision is part of the call's line in the session log.

- Read: `ToolRegistry::phase`, `ToolRegistry::decide`, then `ApprovalScope` and `ApprovedPlan`.
- Run: `cargo test -p anvil-core every_write_edit_and_shell_call_asks_and_a_no_changes_nothing`

## 5. The file boundary

**`crates/anvil-core/src/tools/workspace.rs`, `ToolContext::checked_path` in `crates/anvil-core/src/tools/mod.rs`**

Every file tool calls `checked_path` before it opens anything. It refuses spellings Windows would fold onto another name (`win32_fold`), resolves `..`, junctions, symbolic links and letter case, and requires the result to lie in the project folder. `holds_secrets` refuses credential and key files even inside the project, `inside_git_dir` refuses writes into any git directory, and `Workspace::protected` holds the policy file and the log folder, which are never written. `crates/anvil-core/src/tools/boundary_tests.rs` tries every tool against every spelling.

- Read: `ToolContext::checked_path`, then `is_within_any_case`.
- Run: `cargo test -p anvil-core boundary_link_escape_is_refused`, then `cargo test -p anvil-core boundary_windows_drive_paths_are_refused` and `cargo test -p anvil-core file_tools_cannot_write_the_policy_file_or_the_log_folder`.

## 6. Running a command

**`crates/anvil-types/src/shell.rs`, `crates/anvil-core/src/tools/permissions.rs`, `crates/anvil-core/src/tools/shell.rs`**

`split_command` is the conservative parser: it refuses every shell metacharacter and returns an argument vector. `CommandPattern::parse` holds the rules a policy's patterns pass: the subcommand of a package manager, build tool or interpreter is spelled out, and shells, installers and network clients are not accepted. `ShellAllowlist::checked` is the whole decision about a command: its first words must be exactly a pattern's, a batch file takes no argument `cmd.exe` would read, and `argument_refusal` refuses arguments that name a path outside the project or a file the file tools refuse. `run_command` is the one way a program starts: it calls `checked` itself, finds the program with `resolve_program` and starts it as an argument list, with no shell; a batch file a pattern names runs through `cmd.exe`. The `shell` tool cannot be built without an allowlist. Nothing isolates a program once it starts: it runs with the user's rights.

- Read: `ShellAllowlist::checked`, then `run_command`.
- Run: `cargo test -p anvil-core allowlist_mode_starts_the_program_without_a_shell`

## 7. git

**`crates/anvil-core/src/git.rs`**

Anvil starts git in the project only for a git command the allowlist lets the model run. `allowlisted` is the way it does so: a cleared environment and `-c` settings that turn off git's hook scripts, the file system monitor, pagers, editors and remotes, plus a refusal when the repository's own config names a filter, an alias or a signing program. `crates/anvil-core/tests/one_git_entry.rs` fails when any other code starts git in a project.

- Read: `allowlisted`, then `safe_git`.
- Run: `cargo test -p anvil-core hooks_planted_in_the_repository_do_not_run`

## 8. What child processes inherit

**`crates/anvil-types/src/child_env.rs`**

The one list of environment variables a program Anvil starts may receive: `PATH`, the user's folders, the temp folders, what Windows needs to start programs and the Rust toolchain folders. The list is fixed; nothing adds a name to it. Every `Command` in non-test code calls `env_clear()` and then adds `vars()`; `crates/anvil-core/tests/children_start_clean.rs` scans the source for any that does not.

- Read: `vars`.
- Run: `cargo test -p anvil-core a_child_process_that_prints_its_environment_shows_no_key`

## 9. Redaction and untrusted data

**`crates/anvil-types/src/redact.rs`, `crates/anvil-core/src/guard.rs`, `crates/anvil-core/src/context/instructions.rs`**

`Redactor` holds the built-in secret shapes, the values of secret-looking environment variables and the policy's patterns, and replaces each match with `[REDACTED:<kind>]`. `DataGuard` is the one choke point between a tool and the conversation: `ToolRegistry::execute` passes every result through `DataGuard::redact` before anything else, then `DataGuard::wrap` puts it inside `<untrusted-data id="NONCE">` delimiters, escaping anything in the content that looks like a marker. `project_instruction` reads the one guidance file a repository may give the model, and the loop passes it through the same guard.

- Read: `DataGuard::wrap`, then `Redactor::redact`.
- Run: `cargo test -p anvil-core an_instruction_file_cannot_close_the_untrusted_data_element`

## 10. What stays on disk

**`crates/anvil-core/src/agent/mod.rs`, `crates/anvil-types/src/private_fs.rs`**

The loop writes no file. The plan lives in `AgentLoop.plan`, shared with the `complete_step` tool, and reaches the UI as a `PlanUpdated` event; the conversation and its compaction summaries live in memory; tool output over the cap is cut with a note. `private_fs` is the one module that creates a file for Anvil itself. It has three uses: the session log, the probe file that `anvil check` and `anvil setup` add to the log folder and that removes itself, and the policy file `anvil setup` writes when an administrator asks for it.

- Read: `AgentLoop::run_plan`.
- Run: `cargo test -p anvil-cli a_session_writes_only_the_files_it_was_asked_to_and_its_log`

## 11. The session log

**`crates/anvil-core/src/log/record.rs`, `crates/anvil-core/src/log/chain.rs`, `crates/anvil-core/src/log/file.rs`, `crates/anvil-cli/src/log.rs`**

`LogRecord` is one line and `LogEvent` what it can say; `LogEvent::redacted` takes every event apart field by field, so a field cannot be added without passing the redactor. `seal` computes each line's SHA-256 over its canonical JSON, which includes the hash of the line before; `verify` re-serializes every line, requires the same bytes and checks the chain. `session_log_path` names the file under the policy's log folder. `SessionLog::append` redacts and writes one line, and notices a file that something else removed or changed. In the binary, `Recorder` turns loop events into log events; `Recorder::open` creates the file before the first model request, and the recorder is also the gate that stops every later tool call and model request after a failed write. [LOG_FORMAT.md](LOG_FORMAT.md) describes the format, and `crates/anvil-core/tests/log_format_doc.rs` holds that document to the code.

- Read: `LogEvent`, `seal` and `verify`, then `SessionLog::append` and `line_of` in `crates/anvil-cli/src/log.rs`.
- Run: `cargo test -p anvil-core the_chain_detects_an_edit_a_removal_and_a_reorder_at_the_right_line`, then `cargo test -p anvil-cli every_event_type_appears_in_the_log_of_a_scripted_session`.

## 12. `anvil check`

**`crates/anvil-cli/src/check.rs`**

`installed` reports on the installed policy row by row and skips the rows that would act on a policy that is not safely owned. `draft` validates a file without the network. `logs` verifies one log or every log under a folder and stops at the first break, naming the file, the line and what is wrong.

- Read: `installed`, then `session_rows`.
- Run: `cargo test -p anvil-cli an_endpoint_that_does_not_answer_is_a_failed_row_not_a_crash`

## 13. Tests that guard the structure

These tests read the source tree or the repository instead of calling a function, so a structural rule cannot be broken by accident.

- `crates/anvil-core/tests/one_http_client.rs`: only `net.rs` builds an HTTP client (`cargo test -p anvil-core only_the_net_module_builds_an_http_client`).
- `crates/anvil-core/tests/children_start_clean.rs`: every program starts from a cleared environment (`cargo test -p anvil-core every_non_test_command_starts_from_a_cleared_environment`).
- `crates/anvil-core/tests/one_git_entry.rs`: every project git call goes through `git.rs` (`cargo test -p anvil-core only_the_git_module_starts_git_in_a_project`).
- `crates/anvil-types/tests/workflows.rs`: least-privilege, pinned workflows and the release assets (`cargo test -p anvil-types every_action_is_pinned_to_a_commit_sha`).
- `crates/anvil-types/tests/docs_match_code.rs`: the tests named in SECURITY_TESTS.md exist, and SETUP.md lists every policy key (`cargo test -p anvil-types every_test_named_in_security_tests_exists`).
- `crates/anvil-types/tests/removed_stays_removed.rs`: the source tree names no second way to configure, extend or approve (`cargo test -p anvil-types nothing_that_was_removed_is_named_in_the_source_tree`).

To see sessions run end to end with a scripted model, read `crates/anvil-cli/src/session_tests.rs`; what the wiring builds from a policy is in `crates/anvil-cli/src/wiring/tests.rs`.
