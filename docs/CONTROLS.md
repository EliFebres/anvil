# Control mapping

Which NIST SP 800-53 and SP 800-171 controls Anvil's features can support, the feature that supports each, and the claim in [SECURITY_TESTS.md](SECURITY_TESTS.md) whose test proves the feature.

**Anvil holds no certification, has had no independent assessment, and does not by itself satisfy any control.** A control is satisfied by an organization's system as a whole: its policies, people, processes and technology. Anvil is one component on a workstation, and this page says which control objectives its features can contribute to, so an assessor knows what to look at. Whether a control is met in a given system is the organization's determination.

## Sources and revisions

- **NIST SP 800-53 Revision 5**, "Security and Privacy Controls for Information Systems and Organizations", <https://doi.org/10.6028/NIST.SP.800-53r5> (the publication page <https://csrc.nist.gov/pubs/sp/800/53/r5/upd1/final> lists it as published September 2020, including updates as of December 10, 2020, and notes release 5.2.0 of the control catalog on August 27, 2025). Identifiers and titles below were checked against the Revision 5 PDF on 2026-11-19. Titles are written in title case here; the publication prints them in capitals.
- **NIST SP 800-171 Revision 3**, "Protecting Controlled Unclassified Information in Nonfederal Systems and Organizations", May 2024, <https://doi.org/10.6028/NIST.SP.800-171r3> (publication page <https://csrc.nist.gov/pubs/sp/800/171/r3/final>). Identifiers, titles and each requirement's source control were checked against the Revision 3 PDF on 2026-11-19.
- **This page maps to SP 800-171 Revision 3.** Revision 3 numbers requirements `03.FF.RR` (for example `03.01.02`) and has 17 families, including Supply Chain Risk Management (`03.17`). Revision 2 numbered them `3.F.R` with a different breakdown, so a Revision 2 identifier cannot be read off this table.

## Families covered

| SP 800-53 family | SP 800-171 Rev. 3 family | Anvil's part |
|---|---|---|
| AC: Access Control | 03.01 Access Control | A person's answer before every file change and command, the file boundary, least functionality of the agent. |
| AU: Audit and Accountability | 03.03 Audit and Accountability | The hash-chained session log and its fail-closed writes. |
| CM: Configuration Management | 03.04 Configuration Management | The policy file, its ownership check, the list of allowed programs. |
| IA: Identification and Authentication | 03.05 Identification and Authentication | Handling of the endpoint key; mutual TLS. |
| SC: System and Communications Protection | 03.13 System and Communications Protection | One allowed address, TLS, no redirects. |
| SI: System and Information Integrity | 03.14 System and Information Integrity | Input validation, redaction, untrusted-data delimiters, integrity of records and releases. |
| SR: Supply Chain Risk Management | 03.17 Supply Chain Risk Management | Release provenance, SBOM, dependency gate, pinned build. |

## SP 800-53 Revision 5

| control | Anvil feature | claims |
|---|---|---|
| AC-3 Access Enforcement | Every tool call that changes a file or runs a command asks a person; file tools are confined to the project and refused on secret files, the policy file and the log folder. | `PERM-6`, `FS-1`, `FS-3`, `FS-5` |
| AC-4 Information Flow Enforcement | Requests go only to the `host:port` of the policy's endpoint; the key only to that host; tool output is redacted before it flows to the model; programs start without keys. | `NET-1`, `NET-4`, `RED-1`, `KEY-4` |
| AC-6 Least Privilege | Commands are off unless the policy lists them; a program that fetches from the network or installs software runs only when the policy names it; nothing in a repository adds to what Anvil may do. | `SH-1`, `SH-4`, `REPO-1` |
| AC-6(9) Log Use of Privileged Functions | Every tool call is recorded with its decision; a refusal names the policy key or the built-in rule. | `LOG-8` |
| AU-2 Event Logging | Requests, plans and plan answers, model requests, tool calls with their decisions and results, file changes, refusals, undos and the end of each task and session are recorded. | `LOG-8`, `LOG-9` |
| AU-3 Content of Audit Records | Each line carries a local time with its offset, its sequence number, the session, the Windows user and machine and the event; the first line carries the version, commit, binary hash, policy hash, project folder, Windows version and model endpoint. `docs/LOG_FORMAT.md` lists every field. | `LOG-11`, `LOG-9`, `LOG-13` |
| AU-5 Response to Audit Logging Process Failures | A session whose log cannot be created does not start, and after a failed write nothing further runs. | `LOG-5`, `LOG-6` |
| AU-8 Time Stamps | Each line has a local `time` with its offset from UTC and millisecond precision, from the workstation clock. | `LOG-11` |
| AU-9 Protection of Audit Information | Hash chain over a canonical form; a tampered, cut-and-resealed or replaced line is detected (an end cut or a full rewrite is not); file tools never write the log folder; `anvil check --log`. | `LOG-1`, `LOG-2`, `LOG-6`, `FS-5` |
| AU-12 Audit Record Generation | Every session creates its log before the first model request, in the folder the policy names. | `LOG-5`, `LOG-7` |
| CM-5 Access Restrictions for Change | The policy must be owned and writable only by administrators; file tools never write it. | `POL-2`, `FS-5` |
| CM-6 Configuration Settings | One policy file holds every setting and is required; an unknown key stops Anvil; `anvil check` validates the file and says what it allows. | `POL-3`, `POL-4`, `POL-7`, `POL-8` |
| CM-7 Least Functionality | The binary has three commands and no update, upload or extension mechanism; commands are off by default. | `NET-11`, `SH-1`, `REPO-2` |
| CM-7(2) Prevent Program Execution | Shell mode `off`; nothing a repository ships is run. | `SH-1`, `REPO-1` |
| CM-7(5) Authorized Software: Allow-by-exception | Allowlist mode starts only listed programs with plain arguments, without a shell. | `SH-2`, `SH-3` |
| CM-8 System Component Inventory | Each release carries a CycloneDX SBOM of the binary's dependencies. | `SUP-4` |
| CM-11 User-installed Software | Package installs (`pip`, `npm`, `cargo`, `gem` and the others the code lists) are refused unless the policy names them. | `SH-4` |
| IA-5 Authenticator Management | The key comes only from the one environment variable the policy names, never from a file or the repository; it goes only to its host and is redacted from errors. | `KEY-1`, `KEY-2`, `NET-4` |
| SC-7 Boundary Protection | One HTTP client checks every request against the one allowed address; no redirects; a proxy only when the policy names one. | `NET-1`, `NET-2`, `NET-5`, `NET-7` |
| SC-7(5) Deny by Default: Allow by Exception | Only the `host:port` of the policy's `[model] endpoint` is reachable. | `NET-1` |
| SC-8 Transmission Confidentiality and Integrity | https except to a loopback endpoint; checked when the policy is read, when the session is wired and on every request. | `NET-3` |
| SC-8(1) Cryptographic Protection | TLS through rustls; the policy's CA bundle replaces the system store; mutual TLS. Not FIPS-validated (see below). | `NET-3`, `NET-6` |
| SI-7 Software, Firmware, and Information Integrity | Release provenance attestations and checksums; log lines sealed by hash. | `SUP-4`, `LOG-1` |
| SI-10 Information Input Validation | The policy is validated with unknown keys refused; paths are resolved and checked before use; commands are parsed conservatively and started without a shell. | `POL-3`, `FS-1`, `FS-2`, `SH-2` |
| SI-12 Information Management and Retention | Anvil stores only the session log. It holds requests, plans, tool arguments and the start of command output in full, so it holds source code; redaction happens before anything is logged or reaches the model. Anvil never deletes or rotates a log: retention of the logs, and who may read them, is the organization's. | `DATA-1`, `LOG-9`, `LOG-12`, `RED-1` |
| SR-3 Supply Chain Controls and Processes | `cargo deny` gate (advisories, licenses, banned crates, crates.io only; a CI check, not a test); pinned actions; least-privilege workflows; locked builds. | `SUP-1`, `SUP-2`, `SUP-3` |
| SR-4 Provenance | SLSA build provenance attestation for every released file. | `SUP-4` |
| SR-11 Component Authenticity | `SHA256SUMS` and `gh attestation verify` let IT check a binary came from the tagged release workflow. | `SUP-4` |

## SP 800-171 Revision 3

The source controls in brackets are the ones Revision 3 itself names for each requirement.

| requirement | Anvil feature | claims |
|---|---|---|
| 03.01.02 Access Enforcement [AC-03] | A person's answer before each change and command, and the file boundary. | `PERM-6`, `FS-1`, `FS-3`, `FS-5` |
| 03.01.03 Information Flow Enforcement [AC-04] | One allowed address, key binding, redaction, cleared child environment. | `NET-1`, `NET-4`, `RED-1`, `KEY-4` |
| 03.01.05 Least Privilege [AC-06, AC-06(01), AC-06(07), AU-09(04)] | Restrictive policy defaults; nothing in a repository adds to what Anvil may do. | `SH-1`, `SH-4`, `REPO-1` |
| 03.03.01 Event Logging [AU-02] | The session log's event types. | `LOG-7`, `LOG-8` |
| 03.03.02 Audit Record Content [AU-03, AU-03(01)] | The fields of each line. | `LOG-11` |
| 03.03.03 Audit Record Generation [AU-11, AU-12] | A log for each session, created before the first request. Retention is the organization's. | `LOG-5`, `LOG-7` |
| 03.03.04 Response to Audit Logging Process Failures [AU-05] | Fail closed: no log, no session. | `LOG-5`, `LOG-6` |
| 03.03.07 Time Stamps [AU-08] | A local time stamp with its offset from UTC on each line. | `LOG-11` |
| 03.03.08 Protection of Audit Information [AU-09, AU-09(04)] | Hash chain, verifier, a log folder the file tools never write. | `LOG-1`, `LOG-2`, `FS-5` |
| 03.04.02 Configuration Settings [CM-06] | One required policy file holds every setting. | `POL-4`, `POL-7` |
| 03.04.05 Access Restrictions for Change [CM-05] | Administrator-owned policy that the file tools never write. | `POL-2`, `FS-5` |
| 03.04.06 Least Functionality [CM-07, CM-07(01)] | Commands off by default; three commands and no extension mechanism. | `SH-1`, `REPO-2`, `NET-11` |
| 03.04.08 Authorized Software: Allow by Exception [CM-07(05)] | The policy's list of allowed commands. | `SH-2`, `SH-3` |
| 03.04.10 System Component Inventory [CM-08, CM-08(01)] | Release SBOM. | `SUP-4` |
| 03.05.12 Authenticator Management [IA-05] | Key handling. | `KEY-1`, `KEY-2`, `NET-4` |
| 03.13.01 Boundary Protection [SC-07] | One checked HTTP client, no redirects. | `NET-1`, `NET-2`, `NET-7` |
| 03.13.06 Network Communications: Deny by Default: Allow by Exception [SC-07(05)] | The policy's `[model] endpoint` is the one allowed address. | `NET-1` |
| 03.13.08 Transmission and Storage Confidentiality [SC-08, SC-08(01), SC-28, SC-28(01)] | TLS in transit. At rest, Anvil does not encrypt and sets no access list of its own; its log files inherit the access list of the log folder. Storage encryption is the organization's (disk encryption). | `NET-3`, `NET-6` |
| 03.14.08 Information Management and Retention [SI-12] | Only the session log is stored; its text is redacted before it is written. | `DATA-1`, `LOG-9`, `LOG-12`, `RED-1` |
| 03.17.03 Supply Chain Requirements and Processes [SR-03] | Dependency gate, pinned workflows, provenance. | `SUP-1`, `SUP-2`, `SUP-4` |

## What Anvil does not provide

These are named so an assessor does not look for them.

- **SC-13 Cryptographic Protection / 03.13.11 Cryptographic Protection.** Anvil's TLS uses rustls with the aws-lc-rs provider in its default (non-FIPS) mode. It makes no FIPS 140 claim.
- **SC-28 Protection of Information at Rest** beyond file permissions: session logs are plain files; encrypt the disk.
- **CM-14 Signed Components.** Binaries are not code-signed; provenance attestations and checksums are provided instead.
- **IA-2 identity in records.** Log records name the operating system user from the environment, not a single sign-on identity, and Anvil has no authentication of its own.
- **AU-6 review, AU-4 storage capacity and AU-11 retention**, and any export to a SIEM: the organization collects, keeps and reviews the logs; syslog and event log export are not built. Anvil keeps no second copy of a log (AU-9(2)); collecting the log folder to another system is the organization's part.
- **Operating system process isolation** (SC-39): Anvil has no container or sandbox for the programs it starts; an allowed program runs with the user's rights.
