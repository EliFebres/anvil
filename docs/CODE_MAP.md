# Code map

Every module of Anvil: what it does, the security rule it enforces, and the tests that cover it. The map ends with a reading order for an engineer learning the code. Paths are relative to the repository root.

There are three crates. `anvil-types` depends on neither of the others, `anvil-core` depends on `anvil-types`, and `anvil-cli`, the binary, depends on both. Run a test with `cargo test -p <crate> <test name>`. A test file beside a module (`tests.rs`, `*_tests.rs`) or a `#[cfg(test)]` block at its end holds the module's tests; the tests named here are the ones to start with. [SECURITY_TESTS.md](SECURITY_TESTS.md) lists every security claim next to all of its tests, and [`../SECURITY.md`](../SECURITY.md) explains the rules themselves.

## `anvil-types`: the policy and the shared rules

Its only logic is validation. It uses no async runtime and no HTTP client.

| Module | What it does | Rule it enforces | Tests |
|---|---|---|---|
| `policy/mod.rs` | The schema of the policy file, `parse`, `load` and the fixed `system_path`. | The policy is the only source of settings. An unknown key, another version or a value a session would refuse later is refused when the file is read. | `policy/tests.rs`: `an_unknown_key_anywhere_is_an_error_that_names_it` |
| `policy/model.rs` | The `[model]` table: the provider, the Foundry resource, sign-in, the planner and the executor. `ModelPolicy::targets` resolves them to the models of a session. | Foundry addresses are built from the resource name alone, and a name that could point at another host is refused. | `policy/tests.rs`: `a_foundry_policy_builds_its_addresses_from_the_resource_name_alone` |
| `policy/ownership.rs` | Reads who may change the policy file. | Only an administrator may change the policy; a file a user can write is refused. | `a_policy_the_current_user_owns_is_refused_and_the_message_says_how_to_fix_it` |
| `shell.rs` | The `[shell]` table, the conservative command parser and the rules a pattern of `[shell] allow` must pass. | A command is one program with plain arguments; shells, loaders, installers and network clients cannot be allowed. | In the module, and `anvil-core/src/tools/allowlist_tests.rs` |
| `flags.rs` | The flags an allowed command may not carry, and the policy's `[[shell.rules]]`. | A flag that runs code written on the command line is refused; a rule adjusts one program only. | `inline_code_is_refused_in_every_spelling` |
| `deny.rs` | The pattern matcher of `[files] deny`. | A denied path is matched without regard to letter case, like a `.gitignore` line. | In the module |
| `redact.rs` | The secret shapes and the redactor. | Secret-shaped text is replaced before it reaches the model or the log. Redaction cannot be turned off. | `every_built_in_shape_is_replaced_with_its_kind`, `a_secret_learned_during_the_session_is_redacted_by_every_clone` |
| `child_env.rs` | The one list of environment variables a started program receives. | A started program never sees a key or a token. | `the_base_list_passes_and_keys_do_not` |
| `process_env.rs` | The one module that reads Anvil's own environment. | No environment variable configures Anvil. | `tests/env_reads.rs`: `only_one_module_reads_anvils_own_environment` |
| `private_fs.rs` | Creates every file and folder of Anvil's own. | A log file is created once and is never continued or replaced. | `a_log_file_is_created_once_and_nothing_else_writes_it_while_open` |
| `tests/` | Checks of the whole repository: `removed_stays_removed.rs`, `docs_match_code.rs`, `example_policy.rs`, `env_reads.rs`, `workflows.rs`. | Features that are not part of Anvil stay out, documents match the code, workflows hold least privilege. | `nothing_that_was_removed_is_named_in_the_source_tree`, `every_test_named_in_security_tests_exists` |

## `anvil-core`: the loop, the tools, the model and the log

### `agent/`: one request from plan to finish

| Module | What it does | Rule it enforces | Tests |
|---|---|---|---|
| `mod.rs` | `AgentLoop::run_task`: Plan, the person's approval, Build, the finish summary. | Nothing is built before a person approves the plan. | `agent/tests.rs`: `nothing_is_built_before_the_plan_is_approved` |
| `state.rs` | The states and the transition table. | The states are Plan, Build and Done, and no other. | `the_states_are_plan_build_and_done_only` |
| `gate.rs` | `PlanGate`: the questions the loop puts to a person (the plan, a violation, a stuck build). | Only a person's answer moves a task past a gate. | `agent/tests.rs` |
| `plan.rs` | Parses a plan into steps, files and commands. | A plan that does not list its files and commands goes back to the model. | `a_plan_in_the_wrong_shape_is_refused_with_the_exact_reason` |
| `models.rs` | The planner and the executor of a session. | Plan requests go to the planner and Build requests to the executor. | `plan_requests_go_to_the_planner_and_build_requests_to_the_executor` |
| `handover.rs` | What the executor starts from: the approved plan and the files it names. | The executor sees the plan a person approved, word for word, and files only through the file boundary and the redactor. | `the_message_holds_the_plan_word_for_word_and_each_file` |
| `escalation.rs` | Counts failures in a row and describes a stuck build. | The planner takes a step in Build only when a person says so. | `two_failed_calls_in_a_row_pause_the_build_and_the_planner_never_takes_over_unasked` |
| `turn.rs` | Collects one streamed completion into a message. | None of its own. | `agent/tests.rs` |
| `complete_step.rs` | The loop's own tool that ticks a plan step in memory. | The loop writes no file. | `complete_step_ticks_the_plan_in_memory_without_prompting` |
| `checks.rs` | Names the command a project most likely tests with. | The command is named only when the allowlist permits it. | `a_test_command_the_allowlist_does_not_permit_is_not_named` |
| `prompts.rs` | Builds the system prompt from the files under `prompts/`. | The prompt names no user, machine or home folder. | `the_environment_names_no_user_host_or_path` |
| `summary.rs` | The finish summary of a task. | None of its own. | `the_finish_summary_counts_lines_tools_tokens_and_tests` |
| `events.rs` | The events the loop emits for the UI and the log. | None of its own. | `agent/tests.rs` |

### `tools/`: what the model can call

| Module | What it does | Rule it enforces | Tests |
|---|---|---|---|
| `mod.rs` | The registry: `ToolRegistry::phase`, `PhaseTools::execute`, `ToolRegistry::decide`, `ToolContext::checked_path`. | In Plan only the read tools exist. Every call takes one path and ends in one decision. | `tools/tests.rs`: `the_plan_phase_has_the_read_tools_only_and_runs_no_write_tool_or_command` |
| `permissions.rs` | How a call is decided, and the run-time checks on a command and its arguments. | A program not on the allowlist does not start; no argument leaves the project or names a secret file. | `tools/allowlist_tests.rs`: `a_program_not_on_the_allowlist_does_not_start` |
| `workspace.rs` | The file boundary: which paths the file tools may open or write. | File tools stay in the project folder. Secret files, denied paths, git directories, the policy file and the log folder are closed, under every name. | `tools/boundary_tests.rs`: `boundary_link_escape_is_refused`, `a_denied_path_is_blocked_under_every_name_that_leads_to_it` |
| `read_file.rs`, `grep.rs`, `glob.rs`, `list_dir.rs`, `outline.rs` | The read tools. The searches share one walk (`walk` in `glob.rs`), which honors `.gitignore` and does not enter a dependency or build output folder unless the call points into one. | Every path passes the file boundary; text is redacted as a whole file before lines are picked. | In each module, and `tools/boundary_tests.rs` |
| `replace_lines.rs` | Replaces a range of lines when the call quotes them exactly. | A change that does not match the file changes nothing and returns the current lines. | `a_mismatch_changes_no_byte_and_returns_the_lines_as_they_are` |
| `write_file.rs` | Creates a file, or replaces a short one whole. | A long existing file is changed only by exact line ranges. | In the module |
| `delete_file.rs` | Deletes one file. | The same boundary as a write; never a folder. | In the module |
| `preview.rs` | Works out the change of a call before a person is asked. | A person approves the change that will be written. | `the_prompt_shows_the_change_of_the_call_it_asks_about_and_never_an_earlier_one` |
| `shell.rs` | The `shell` tool and `run_command`, the one place a program is started for the model. | A command starts without a shell, from a cleared environment, in the project root, under a time limit. | `a_timeout_ends_the_whole_process_tree_not_only_the_command`, `tests/children_start_clean.rs` |
| `snapshot.rs` | Finds what a command changed in the project. | A command that changed a secret file, a git directory or a file the plan did not name is put to the person. | `secret_files_and_git_directories_are_watched_in_ignored_and_build_output_folders` |
| `undo.rs` | Holds what a task changed, in memory, for `/undo`. | Undo is the person's action and restores every kind of file change. | `undo_brings_back_a_deleted_file`, `the_model_cannot_call_undo` |
| `line_endings.rs`, `output.rs`, `arg_errors.rs` | Line endings of written files, output truncation, and the message for arguments that do not fit a schema. | None of their own. | In each module |

### The rest of `anvil-core`

| Module | What it does | Rule it enforces | Tests |
|---|---|---|---|
| `net.rs` | The egress list and the one HTTP client. | A request goes only to a `host:port` the policy gives. Redirects are off. A secret header goes only to its own host. Certificates are always verified. | `net/tests.rs`: `a_host_or_port_other_than_the_endpoint_is_refused_before_any_connection`, `an_api_key_never_reaches_another_host`; `tests/one_http_client.rs`: `no_code_turns_certificate_verification_off` |
| `provider/mod.rs` | The `Provider` trait and `from_policy`, which builds the provider of one model. | The loop never knows which protocol it talks to. | In the module |
| `provider/openai.rs` | The OpenAI chat completions protocol. | None of its own; it sends through `net.rs`. | In the module |
| `provider/anthropic.rs` | The Anthropic Messages protocol. | None of its own; it sends through `net.rs`. | `a_request_goes_to_the_messages_path_with_the_version_and_the_key` |
| `provider/entra.rs` | Entra ID sign-in through the Azure CLI. | The token is asked of a fixed program with fixed arguments, kept in memory and redacted by value. | `a_token_is_fetched_once_with_the_fixed_arguments_and_reused` |
| `provider/credential.rs` | What authenticates a request: nothing, an API key or a bearer token. | A key is read from the one variable the policy names. | In the module |
| `provider/budget.rs` | The session's token budget, shared by both models. | No request starts past `[limits] session_tokens`. | `session_budget_is_incomplete_not_a_provider_error` |
| `provider/http.rs`, `sse.rs`, `retry.rs`, `types.rs`, `error.rs` | The shared streaming pipeline, event framing, backoff, and the data and errors that cross the provider boundary. | A server's error text is redacted before it is kept. | In each module |
| `provider/text_tools.rs` | Tool calls written as text, for `[model] tool_calls = "text"`. | A call written as text is under the same rules as a native one. | `a_call_written_as_text_executes_in_build_and_cannot_run_a_write_tool_in_plan` |
| `provider/models.rs` | Asks a server which models it serves, for `anvil check` and `anvil setup`. | None of its own. | In the module |
| `guard.rs` | Redacts every tool result and wraps it in untrusted-data delimiters. | Data from a file or a program is never read as instructions. | `content_cannot_close_the_element_or_open_a_fake_one` |
| `context/` | The conversation, its compaction and the one guidance file of a project. | Only `CLAUDE.md` or `AGENTS.md` in the project root is read, as untrusted data. | `only_the_file_in_the_project_root_is_read` |
| `git.rs` | The one way Anvil starts git in a project. | No hook, filter, alias, pager, editor or remote of the repository runs. | `hooks_planted_in_the_repository_do_not_run`, `tests/one_git_entry.rs` |
| `job.rs` | Places Anvil in a kill-on-close Windows Job Object. | Every started program ends when Anvil ends. | `tests/job_object.rs`: `a_started_program_ends_when_anvil_is_ended_from_outside` |
| `log/record.rs`, `chain.rs`, `file.rs` | The log line, the hash chain and the appender. | Every text is redacted before it is written. An edited, removed or reordered line breaks the chain. | `the_chain_detects_an_edit_a_removal_and_a_reorder_at_the_right_line`, `every_text_passes_the_redactor_before_it_is_written`, `tests/log_format_doc.rs` |
| `outline/` | The structural reader behind the `outline` tool. | None of its own. | In the module |
| `test_support.rs`, `provider/fake.rs` | Test doubles, behind the `test-support` feature. | They are not part of the released binary. | Used by the tests |

## `anvil-cli`: the `anvil` binary

| Module | What it does | Rule it enforces | Tests |
|---|---|---|---|
| `main.rs` | Joins the job object, loads the policy, refuses `anvil run` without a terminal. | The policy is read from its fixed path before anything else. | `tests/cli.rs` |
| `cli.rs` | The command line. | Three commands and no flag that approves anything. | `the_subcommands_are_run_setup_and_check_and_nothing_else` |
| `wiring.rs` | `Wiring::new`: the one place the policy turns into behaviour. | The allowed addresses are fixed before any request. | `wiring/tests.rs`: `the_budget_and_the_context_window_come_from_the_policy` |
| `commands.rs` | The session: the request loop, `/undo`, the token limit. | A session at its token limit ends. | `session_tests.rs`: `a_session_at_its_token_limit_ends_and_starts_no_further_request` |
| `log.rs` | Turns loop events into log lines. | A session whose log cannot be written stops. | `a_log_write_that_fails_stops_the_session` |
| `check.rs` | `anvil check`: the installed policy, a draft, or logs. | A failure is a row with its fix, and a policy that is not safely owned is not acted on. | `check/tests.rs` |
| `setup/` | `anvil setup`: the questions, the file it writes, the command lists, and the machine behind the `World` trait. | The wizard never asks for a key and never replaces a policy unasked. | `setup/tests.rs`: `pressing_enter_throughout_yields_the_safest_policy` |
| `frontend.rs` | Gathers what the UI shows and bridges prompts to it. | None of its own. | `session_tests.rs` |
| `tui/` | The full-screen UI. Everything is pure except `runner.rs`, which owns the terminal. | A paste never answers a question, and a prompt shows the whole change before it takes a yes. | `pasted_text_never_answers_a_prompt`, the `insta` snapshots under `tui/snapshots/` |
| `tui/readme_screens.rs` | Draws the pictures of the UI in `README.md` from the UI's own code. | A document shows only screens Anvil has. | `the_readme_screens_are_what_the_ui_draws` |
| `session_tests.rs` | Whole sessions with a scripted provider. | The session-level proof of the approval, file and log rules. | `a_hostile_repository_changes_nothing` |
| `fake_model_tests.rs` | Whole sessions against a local fake model server, through the real providers and `net.rs`. | The same rules with both models and both protocols, including the attempts to break them. | `a_planner_that_calls_a_write_tool_or_a_command_before_approval_changes_nothing` |

## What the command rules do not do

`pytest`, `cargo`, `npm` and every other allowed program run the project's own code with the user's rights. The allowlist and the argument rules decide which program starts and with which words; they are not a sandbox. [`../SECURITY.md`](../SECURITY.md) states the limits.

## Reading order

The order follows a session. Each stop names what to read and one test to run.

1. **The policy file.** `crates/anvil-types/src/policy/mod.rs`, `policy/model.rs`, `policy/ownership.rs`. Read `load_checked`, then `parse`, `ownership::check` and `ModelPolicy::targets`. Run `cargo test -p anvil-types an_unknown_key_anywhere_is_an_error_that_names_it`.
2. **From the policy to a session.** `crates/anvil-cli/src/main.rs`, `wiring.rs`, `commands.rs`. Read `start`, `Wiring::new`, `Wiring::models`, then `serve`. Run `cargo test -p anvil-cli a_hostile_repository_changes_nothing`.
3. **The loop.** `crates/anvil-core/src/agent/mod.rs`, `state.rs`, `plan.rs`, `gate.rs`. Read `AgentLoop::run_task` and `state::transition`. Run `cargo test -p anvil-core nothing_is_built_before_the_plan_is_approved`.
4. **Two models.** `agent/models.rs`, `handover.rs`, `escalation.rs`. Read `model_for` and `pause_if_stuck` in `agent/mod.rs`. Run `cargo test -p anvil-core plan_requests_go_to_the_planner_and_build_requests_to_the_executor`.
5. **Deciding a tool call.** `crates/anvil-core/src/tools/mod.rs`, `permissions.rs`. Read `ToolRegistry::phase`, `PhaseTools::execute`, then `ToolRegistry::decide`. Run `cargo test -p anvil-core the_plan_phase_has_the_read_tools_only_and_runs_no_write_tool_or_command`.
6. **The file boundary.** `tools/workspace.rs` and `ToolContext::checked_path`. Run `cargo test -p anvil-core boundary_link_escape_is_refused`.
7. **Changing a file.** `tools/replace_lines.rs`, `write_file.rs`, `undo.rs`. Run `cargo test -p anvil-core a_mismatch_changes_no_byte_and_returns_the_lines_as_they_are`, then `cargo test -p anvil-core undo_restores_a_changed_file_byte_for_byte_with_its_line_endings`.
8. **Starting a command.** `crates/anvil-types/src/shell.rs`, `flags.rs`, `child_env.rs`, then `crates/anvil-core/src/tools/shell.rs`, `snapshot.rs`, `git.rs`, `job.rs`. Run `cargo test -p anvil-core a_program_not_on_the_allowlist_does_not_start`, then `cargo test -p anvil-core a_child_process_that_prints_its_environment_shows_no_key`.
9. **Redaction and untrusted data.** `crates/anvil-types/src/redact.rs`, `crates/anvil-core/src/guard.rs`, `context/instructions.rs`. Run `cargo test -p anvil-core an_instruction_file_cannot_close_the_untrusted_data_element`.
10. **The one way out of the process.** `crates/anvil-core/src/net.rs`, then `provider/mod.rs`, `openai.rs`, `anthropic.rs`, `entra.rs`, `budget.rs`. Run `cargo test -p anvil-core a_host_or_port_other_than_the_endpoint_is_refused_before_any_connection`.
11. **The session log.** `crates/anvil-core/src/log/record.rs`, `chain.rs`, `file.rs`, then `crates/anvil-cli/src/log.rs`. Run `cargo test -p anvil-core the_chain_detects_an_edit_a_removal_and_a_reorder_at_the_right_line`.
12. **`anvil setup` and `anvil check`.** `crates/anvil-cli/src/setup/`, `check.rs`. Run `cargo test -p anvil-cli scripted_answers_produce_exactly_the_expected_file_and_it_passes_check`.
13. **Whole sessions.** `crates/anvil-cli/src/fake_model_tests.rs`, then `session_tests.rs`. Run `cargo test -p anvil-cli fake_model_tests`.
14. **Tests that guard the structure.** They read the source tree instead of calling a function: `crates/anvil-core/tests/one_http_client.rs`, `children_start_clean.rs`, `one_git_entry.rs`, and `crates/anvil-types/tests/removed_stays_removed.rs`, `docs_match_code.rs`, `env_reads.rs`, `workflows.rs`.
