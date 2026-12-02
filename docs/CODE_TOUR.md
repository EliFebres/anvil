# Code tour

A reading order for an engineer learning the code. It follows a session: the policy, the wiring, the loop, the checks every tool call passes, the way out to the model, and the log. Each stop names the files, what to look at, and one test to run. Paths are relative to the repository root.

There are three crates. `anvil-types` depends on neither of the others, `anvil-core` depends on `anvil-types`, and `anvil-cli`, the binary, depends on both. Run a test with `cargo test -p <crate> <test name>`. Every test named here passes, and [SECURITY_TESTS.md](SECURITY_TESTS.md) lists the claim each one proves.

## 1. The policy file

**`crates/anvil-types/src/policy/mod.rs`, `policy/ownership.rs`**

The schema of the policy, its validation and its loading. `system_path` returns one literal path. `parse` refuses an unknown key, another version and every value a session would refuse later. `load_checked` runs `ownership::check` first, which requires that only Administrators, SYSTEM or TrustedInstaller own the file and its folder or may change them. `Policy::summary` says in plain sentences what a policy allows.

- Read: `load_checked`, then `parse` and `ownership::check`.
- Run: `cargo test -p anvil-types an_unknown_key_anywhere_is_an_error_that_names_it`

## 2. From the policy to a session

**`crates/anvil-cli/src/main.rs`, `wiring.rs`, `commands.rs`**

`main.rs` loads the policy before anything else and refuses `anvil run` without a terminal. `Wiring::new` is the one place the policy turns into behaviour: the one allowed address, the redactor, the paths the file tools refuse or never write, the commands the `shell` tool may start and the token budget. No file in the project is read there. `commands.rs` holds the session: `serve` waits for a request, runs it as one task and waits again.

- Read: `start` in `main.rs`, `Wiring::new`, then `serve`.
- Run: `cargo test -p anvil-cli a_hostile_repository_changes_nothing`

## 3. The loop: plan, approve, build

**`crates/anvil-core/src/agent/mod.rs`, `agent/state.rs`, `agent/plan.rs`, `crates/anvil-core/src/tools/mod.rs`**

`AgentLoop::run_task` drives one request through `state::transition`: Plan, the person's answer through `PlanGate`, Build, then the finish summary. `plan.rs` parses the plan and the files and commands it names. `ToolRegistry::phase` is the one place that says which tools a phase has: in Plan the read tools only, so a call to a tool that changes a file or starts a program finds no tool. The loop writes no file; the plan and the conversation live in memory.

- Read: `AgentLoop::run_plan`, `ToolRegistry::phase`, then `PhaseTools::execute`.
- Run: `cargo test -p anvil-core during_planning_no_write_tool_or_command_executes_whatever_the_model_sends`

## 4. Deciding a tool call

**`crates/anvil-core/src/tools/mod.rs`, `tools/permissions.rs`**

`ToolRegistry::decide` ends every call in one `Decision`. A tool's own refusal comes first (the file boundary, the allowlist). A tool that only reads runs. The approved plan covers what it named when the policy's `[approvals]` say `plan`. Every other call asks a person, unless they approved that one file or that exact command for the rest of the task (`TaskApprovals`).

- Read: `ToolRegistry::decide`, then `ApprovalScope` and `ApprovedPlan`.
- Run: `cargo test -p anvil-core every_write_edit_and_shell_call_asks_and_a_no_changes_nothing`

## 5. The file boundary

**`crates/anvil-core/src/tools/workspace.rs`, `ToolContext::checked_path` in `tools/mod.rs`**

Every file tool calls `checked_path` before it opens anything. `shape_refusal` judges a path by its spelling, so a network or device path is refused before Windows is asked about it. The rest is resolved the way Windows resolves it and must lie in the project. `holds_secrets` refuses credential and key files, `inside_git_dir` refuses writes into a git directory, and `Workspace::protected` holds the policy file and the log folder. `tools/boundary_tests.rs` tries every tool against every spelling.

- Read: `ToolContext::checked_path`, then `shape_refusal` and `holds_secrets`.
- Run: `cargo test -p anvil-core boundary_link_escape_is_refused`

## 6. Starting a command

**`crates/anvil-types/src/shell.rs`, `crates/anvil-core/src/tools/permissions.rs`, `tools/shell.rs`, `crates/anvil-types/src/child_env.rs`, `crates/anvil-core/src/git.rs`**

`split_command` is the conservative parser: it refuses every shell metacharacter. `CommandPattern::parse` holds the rules a policy's patterns must pass. `ShellAllowlist::checked` is the whole decision about a command, and `argument_refusal` checks each argument like a file tool path. `run_command` is the one place a program starts for the model: it calls `checked` itself, finds the program with `resolve_program`, clears the environment, adds the variables of `child_env::vars` and starts an argument list. `ProcessTree` ends the program and what it started at the time limit. git goes through `git::allowlisted`, which turns off hook scripts, pagers, editors and remotes. Nothing isolates a program once it starts.

- Read: `ShellAllowlist::checked`, then `run_command`.
- Run: `cargo test -p anvil-core a_program_not_on_the_allowlist_does_not_start`, then `cargo test -p anvil-core a_child_process_that_prints_its_environment_shows_no_key`

## 7. After a command, and undo

**`crates/anvil-core/src/tools/snapshot.rs`, `tools/undo.rs`**

`snapshot::take` records the project's files before and after a command, and `changes` compares the two; a change to a secret file, a git directory, the policy file or the log folder is a `Marker::Violation`, which stops the task. `ChangeJournal::apply` is the one place the file tools change a file. It keeps the earlier bytes in memory, and `UndoStack::undo_last` puts them back. Undo is not a tool, so the model cannot reach it.

- Read: `changes`, then `ChangeJournal::apply` and `UndoStack::undo_last`.
- Run: `cargo test -p anvil-core a_created_changed_or_deleted_file_is_found_and_an_untouched_one_is_not`, then `cargo test -p anvil-core undo_restores_a_changed_file_byte_for_byte_with_its_line_endings`

## 8. Redaction and untrusted data

**`crates/anvil-types/src/redact.rs`, `crates/anvil-core/src/guard.rs`, `crates/anvil-core/src/context/instructions.rs`**

`Redactor` holds the built-in secret shapes, the values of secret-looking environment variables and the policy's patterns. `DataGuard` stands between a tool and the conversation: every result is redacted, then wrapped in `<untrusted-data>` delimiters with a nonce the content cannot know. `project_instruction` reads the one guidance file a project may give the model, and the loop passes it through the same guard.

- Read: `DataGuard::wrap`, then `Redactor::redact`.
- Run: `cargo test -p anvil-core an_instruction_file_cannot_close_the_untrusted_data_element`

## 9. The one way out of the process

**`crates/anvil-core/src/net.rs`, `crates/anvil-core/src/provider/`**

`net.rs` is the only module that builds an HTTP client. `Egress::from_model` allows exactly one `host:port`. `HttpRequest::send` runs `Egress::check` before a connection and adds the key only when the request's `host:port` is the one the key belongs to. `provider/` speaks the OpenAI-compatible protocol through that client, with retry, a timeout and the session's token budget.

- Read: `HttpRequest::send`, then `Egress::check`.
- Run: `cargo test -p anvil-core a_host_or_port_other_than_the_endpoint_is_refused_before_any_connection`

## 10. The session log

**`crates/anvil-core/src/log/record.rs`, `log/chain.rs`, `log/file.rs`, `crates/anvil-cli/src/log.rs`**

`LogRecord` is one line and `LogEvent` what it can say. `LogEvent::redacted` takes every event apart field by field, so a field cannot be added without passing the redactor. `seal` hashes a line's canonical JSON, which includes the hash of the line before; `verify` checks a whole file. `SessionLog::append` redacts and writes one line. In the binary, `Recorder` turns loop events into log events (`line_of`) and is the gate that stops every tool call and model request after a failed write. [LOG_FORMAT.md](LOG_FORMAT.md) describes the format.

- Read: `LogEvent`, `seal` and `verify`, then `SessionLog::append` and `line_of`.
- Run: `cargo test -p anvil-core the_chain_detects_an_edit_a_removal_and_a_reorder_at_the_right_line`, then `cargo test -p anvil-cli every_event_type_appears_in_the_log_of_a_scripted_session`

## 11. `anvil setup` and `anvil check`

**`crates/anvil-cli/src/setup/`, `crates/anvil-cli/src/check.rs`**

`setup::run` asks its questions over a reader and a writer, and does everything to the machine through the `World` trait, so a test drives it with scripted answers. `check::installed` reports on the installed policy row by row, `draft` validates a file without the network, and `logs` verifies session logs.

- Read: `setup::run`, then `check::installed`.
- Run: `cargo test -p anvil-cli scripted_answers_produce_exactly_the_expected_file_and_it_passes_check`

## 12. Tests that guard the structure

These tests read the source tree instead of calling a function, so a structural rule cannot be broken by accident.

- `crates/anvil-core/tests/one_http_client.rs`: `cargo test -p anvil-core only_the_net_module_builds_an_http_client`
- `crates/anvil-core/tests/children_start_clean.rs`: `cargo test -p anvil-core every_non_test_command_starts_from_a_cleared_environment`
- `crates/anvil-core/tests/one_git_entry.rs`: `cargo test -p anvil-core only_the_git_module_starts_git_in_a_project`
- `crates/anvil-types/tests/removed_stays_removed.rs`: `cargo test -p anvil-types nothing_that_was_removed_is_named_in_the_source_tree`
- `crates/anvil-types/tests/docs_match_code.rs`: `cargo test -p anvil-types every_test_named_in_security_tests_exists`
- `crates/anvil-types/tests/workflows.rs`: `cargo test -p anvil-types every_action_is_pinned_to_a_commit_sha`

To see whole sessions run with a scripted model, read `crates/anvil-cli/src/session_tests.rs`.
