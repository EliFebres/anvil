# Control mapping

This document is for a compliance reader. It lists which NIST SP 800-53 and SP 800-171 controls Anvil's features can support, the claim in [SECURITY_TESTS.md](SECURITY_TESTS.md) and one test that prove each feature, and what the organization must still provide.

**Anvil claims compliance with no standard.** It holds no certification, has had no independent assessment, and does not by itself satisfy any control. A control is satisfied by an organization's system as a whole: its policies, people, processes and technology. Anvil is one program on a workstation. Whether a control is met in a given system is the organization's determination.

## Sources

- **NIST SP 800-53 Revision 5**, "Security and Privacy Controls for Information Systems and Organizations", <https://doi.org/10.6028/NIST.SP.800-53r5>. Identifiers and titles below were checked against the Revision 5 PDF on 2026-11-19. Titles are written in title case here; the publication prints them in capitals.
- **NIST SP 800-171 Revision 3**, "Protecting Controlled Unclassified Information in Nonfederal Systems and Organizations", May 2024, <https://doi.org/10.6028/NIST.SP.800-171r3>. Identifiers, titles and each requirement's source control were checked against the Revision 3 PDF on 2026-11-19. Revision 3 numbers requirements `03.FF.RR`; a Revision 2 identifier cannot be read off this page.

## SP 800-53 Revision 5

Each row names the claims and, after the colon, one of the tests listed for them. To run a test: `cargo test -p <crate> <test name>`.

| control | what Anvil's feature does | proof | the organization still provides |
|---|---|---|---|
| AC-3 Access Enforcement | A person approves the plan and each file change and command; file tools stay in the project and refuse secret files, the policy file and the log folder. | `POL-9`, `PERM-6`, `FS-1`, `FS-3`, `FS-5`: `every_write_edit_and_shell_call_asks_and_a_no_changes_nothing` | Who may run Anvil, and review of the changes before they merge. |
| AC-4 Information Flow Enforcement | Requests go only to the addresses the policy gives (one endpoint, or the hosts of one Foundry resource); a key or token only to its own address; tool output is redacted before it reaches the model; a command Anvil starts sees no key. | `NET-1`, `NET-4`, `RED-1`, `KEY-4`: `a_host_or_port_other_than_the_endpoint_is_refused_before_any_connection` | Network controls around the workstation. A program the policy allows can use the network by itself. |
| AC-6 Least Privilege | Commands are off unless the policy lists them; a subcommand that downloads or installs runs only when a pattern names it; nothing in a repository adds to what Anvil may do. | `SH-1`, `SH-4`, `REPO-1`: `a_hostile_repository_changes_nothing` | A short command list, and user accounts without administrator rights. |
| AC-6(9) Log Use of Privileged Functions | Every tool call is one log line with its decision; a refusal names the policy key or the built-in rule. | `LOG-8`: `a_command_the_allowlist_refuses_is_one_line_that_names_the_policy_key` | Collection and review of the logs. |
| AU-2 Event Logging | Requests, plans and plan answers, model requests, tool calls, file changes, refusals, undos and the end of each task and session are logged. | `LOG-8`, `LOG-9`: `every_event_type_appears_in_the_log_of_a_scripted_session` | The decision which events matter, and their review. |
| AU-3 Content of Audit Records | Each line carries a local time with its offset, a sequence number, the session, the Windows user and machine and the event; the first line carries the version, commit, binary hash, policy hash, project folder, Windows version and endpoint. [LOG_FORMAT.md](LOG_FORMAT.md) lists every field. | `LOG-11`, `LOG-9`, `LOG-13`: `the_documents_examples_match_the_serializer` | Verified identity: the user name comes from the environment. |
| AU-5 Response to Audit Logging Process Failures | A session whose log cannot be created does not start, and after a failed write no model request and no tool call runs. | `LOG-5`, `LOG-6`: `a_log_write_that_fails_stops_the_session` | Storage capacity and alerting for the log folder. |
| AU-8 Time Stamps | Each line has a local time with its offset from UTC, to the millisecond, from the workstation clock. | `LOG-11`: `every_line_names_when_which_session_who_and_where_and_the_file_verifies` | A synchronized clock. |
| AU-9 Protection of Audit Information | A hash chain over a canonical form detects an edited, removed, moved or re-serialized line; file tools never write the log folder; `anvil check --log` verifies a log. | `LOG-1`, `LOG-2`, `LOG-6`, `FS-5`: `the_chain_detects_an_edit_a_removal_and_a_reorder_at_the_right_line` | A log folder where users can add files but not change them, and collection to another system. The chain does not show lines cut from the end or a file rewritten whole. |
| AU-12 Audit Record Generation | Every session creates its log before the first model request, in the folder the policy names. | `LOG-5`, `LOG-7`: `a_session_writes_one_file_in_the_day_folder_with_the_documented_name` | Retention. Anvil never deletes a log and has no setting for it. |
| CM-5 Access Restrictions for Change | A policy that someone other than an administrator can change is refused; file tools never write it. | `POL-2`, `FS-5`: `a_policy_the_current_user_owns_is_refused_and_the_message_says_how_to_fix_it` | Control of who holds administrator rights. |
| CM-6 Configuration Settings | One required policy file holds every setting; an unknown key stops Anvil; `anvil check` validates the file and says what it allows. | `POL-3`, `POL-4`, `POL-7`, `POL-8`: `an_unknown_key_anywhere_is_an_error_that_names_it` | The policy's content and its distribution. |
| CM-7 Least Functionality | The binary has three commands and no update, upload or extension mechanism; commands are off by default. | `NET-11`, `SH-1`, `REPO-2`: `the_subcommands_are_run_setup_and_check_and_nothing_else` | |
| CM-7(2) Prevent Program Execution | With shell mode `off` no program starts; nothing a repository ships is run. | `SH-1`, `REPO-1`: `with_the_shell_off_the_tool_is_not_offered_and_a_call_to_it_does_not_execute` | |
| CM-7(5) Authorized Software: Allow-by-exception | Allowlist mode starts only listed programs, with plain and checked arguments. | `SH-2`, `SH-3`: `a_program_not_on_the_allowlist_does_not_start` | Software restriction on the workstation itself. Anvil limits only what it starts, and does not sandbox it. |
| CM-8 System Component Inventory | The release workflow writes a CycloneDX SBOM of the binary's dependencies. | `SUP-4`: `release_publishes_checksums_an_sbom_vendored_source_and_provenance` | The inventory the SBOM feeds. |
| CM-11 User-installed Software | A package install (`pip`, `npm`, `cargo`, `gem` and the others the code lists) is refused unless a pattern names it. | `SH-4`: `a_fetch_or_install_is_refused_by_the_tool_unless_a_pattern_names_it` | A policy that names no install command. A build or test command can still download declared dependencies. |
| IA-5 Authenticator Management | The key comes only from the one environment variable the policy names, goes only to its address and is redacted from errors. With Entra sign-in no key is stored: the token comes from the Azure CLI, stays in memory and is redacted by value. | `KEY-1`, `KEY-2`, `KEY-5`, `KEY-6`, `NET-4`: `an_api_key_never_reaches_another_host` | Issuing, storing and rotating the key. Anvil uses no credential store. |
| SC-7 Boundary Protection | One HTTP client checks every request against the one allowed address; no redirects; a proxy only when the policy names one. | `NET-1`, `NET-2`, `NET-5`, `NET-7`: `only_the_net_module_builds_an_http_client` | The network boundary itself. |
| SC-7(5) Deny by Default: Allow by Exception | Only the addresses the policy's `[model]` table gives are reachable by Anvil's own requests. | `NET-1`, `NET-12`: `the_endpoint_is_the_only_allowed_host_and_port` | The same rule for the programs Anvil starts. |
| SC-8 Transmission Confidentiality and Integrity | TLS for every endpoint except loopback. | `NET-3`: `plain_http_is_refused_except_to_loopback` | |
| SC-8(1) Cryptographic Protection | TLS through rustls, verified against the Windows certificate store; the policy can add or name the certificate authorities and a client certificate, and cannot turn verification off. | `NET-3`, `NET-6`, `NET-13`: `a_client_certificate_is_presented_for_mutual_tls` | FIPS-validated cryptography, where required. Anvil's is not. |
| SI-7 Software, Firmware, and Information Integrity | The release workflow writes checksums and attests build provenance; log lines are sealed by hash. | `SUP-4`, `LOG-1`: `a_line_resealed_after_an_edit_still_breaks_the_next_link` | Verifying each release before it is installed. |
| SI-10 Information Input Validation | The policy is validated and unknown keys are refused; paths are judged and resolved before use; commands are parsed conservatively. | `POL-3`, `FS-1`, `FS-2`, `SH-2`: `shell_metacharacters_are_refused_in_allowlist_mode` | |
| SI-12 Information Management and Retention | Anvil stores only the session log, redacted before it is written. The log holds requests, plans and tool arguments in full, so it holds source code. | `DATA-1`, `LOG-9`, `LOG-12`: `a_session_writes_only_the_files_it_was_asked_to_and_its_log` | Who may read the logs, and how long they are kept. |
| SR-3 Supply Chain Controls and Processes | Pinned actions, least-privilege workflows and locked release builds. `cargo deny` runs in CI (advisories, licenses, banned crates, crates.io only); it is a check, not a test. | `SUP-1`, `SUP-2`, `SUP-3`: `every_action_is_pinned_to_a_commit_sha` | Review of new versions before they are rolled out. |
| SR-4 Provenance | The release workflow attests build provenance over every checksummed file. | `SUP-4`: `release_publishes_checksums_an_sbom_vendored_source_and_provenance` | Checking the attestation. |
| SR-11 Component Authenticity | `SHA256SUMS` and `gh attestation verify` let an administrator check that a binary came from the tagged release workflow ([SETUP.md](SETUP.md)). | `SUP-3`, `SUP-4`: `release_runs_only_on_version_tags_and_builds_locked` | Doing that check. Binaries are not code-signed. |

## SP 800-171 Revision 3

The source controls in brackets are the ones Revision 3 itself names for each requirement. The feature, the proof and the organization's part are those of the SP 800-53 row named in the second column.

| requirement | see | claims |
|---|---|---|
| 03.01.02 Access Enforcement [AC-03] | AC-3 | `POL-9`, `PERM-6`, `FS-1`, `FS-3`, `FS-5` |
| 03.01.03 Information Flow Enforcement [AC-04] | AC-4 | `NET-1`, `NET-4`, `RED-1`, `KEY-4` |
| 03.01.05 Least Privilege [AC-06, AC-06(01), AC-06(07), AU-09(04)] | AC-6 | `SH-1`, `SH-4`, `REPO-1` |
| 03.03.01 Event Logging [AU-02] | AU-2 | `LOG-8`, `LOG-9` |
| 03.03.02 Audit Record Content [AU-03, AU-03(01)] | AU-3 | `LOG-11` |
| 03.03.03 Audit Record Generation [AU-11, AU-12] | AU-12 | `LOG-5`, `LOG-7` |
| 03.03.04 Response to Audit Logging Process Failures [AU-05] | AU-5 | `LOG-5`, `LOG-6` |
| 03.03.07 Time Stamps [AU-08] | AU-8 | `LOG-11` |
| 03.03.08 Protection of Audit Information [AU-09, AU-09(04)] | AU-9 | `LOG-1`, `LOG-2`, `FS-5` |
| 03.04.02 Configuration Settings [CM-06] | CM-6 | `POL-4`, `POL-7` |
| 03.04.05 Access Restrictions for Change [CM-05] | CM-5 | `POL-2`, `FS-5` |
| 03.04.06 Least Functionality [CM-07, CM-07(01)] | CM-7 | `SH-1`, `REPO-2`, `NET-11` |
| 03.04.08 Authorized Software: Allow by Exception [CM-07(05)] | CM-7(5) | `SH-2`, `SH-3` |
| 03.04.10 System Component Inventory [CM-08, CM-08(01)] | CM-8 | `SUP-4` |
| 03.05.12 Authenticator Management [IA-05] | IA-5 | `KEY-1`, `KEY-2`, `NET-4` |
| 03.13.01 Boundary Protection [SC-07] | SC-7 | `NET-1`, `NET-2`, `NET-7` |
| 03.13.06 Network Communications: Deny by Default: Allow by Exception [SC-07(05)] | SC-7(5) | `NET-1` |
| 03.13.08 Transmission and Storage Confidentiality [SC-08, SC-08(01), SC-28, SC-28(01)] | SC-8, SC-8(1). In transit only: Anvil does not encrypt at rest. | `NET-3`, `NET-6` |
| 03.14.08 Information Management and Retention [SI-12] | SI-12 | `DATA-1`, `LOG-9`, `LOG-12` |
| 03.17.03 Supply Chain Requirements and Processes [SR-03] | SR-3 | `SUP-1`, `SUP-2`, `SUP-3` |

## What Anvil does not provide

These are named so an assessor does not look for them. The organization provides each.

- **SC-13 Cryptographic Protection / 03.13.11 Cryptographic Protection.** Anvil's TLS uses rustls with the aws-lc-rs provider in its default mode, which is not FIPS-validated. It makes no FIPS 140 claim.
- **SC-28 Protection of Information at Rest.** Session logs are plain files that inherit the access list of the log folder. Encrypt the disk and set the folder's access list.
- **CM-14 Signed Components.** Binaries are not code-signed; checksums and provenance attestations are provided instead.
- **IA-2 Identification and Authentication.** Anvil has no authentication of its own, and log records name the Windows user from the environment, not a single sign-on identity.
- **AU-4, AU-6 and AU-11**: storage capacity, review and retention of the logs, and any export to a SIEM. Anvil keeps one copy of each log and sends it nowhere.
- **SC-39 Process Isolation.** Anvil has no sandbox for the programs it starts; an allowed program runs with the user's rights. The Job Object Anvil joins ends started programs with Anvil and isolates nothing.
