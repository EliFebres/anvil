# Threat model

This document is for a security reviewer. It names what Anvil protects, where the trust boundaries are, who might act against it, how each threat is mitigated and what risk remains. [SECURITY.md](../SECURITY.md) describes the controls themselves; this page does not repeat them.

Each mitigation cites a claim in [SECURITY_TESTS.md](SECURITY_TESTS.md) (`NET-1`, `FS-3`, ...), where the test that proves it is named. A mitigation without such a claim is not described as present. The model and the server it runs on are out of scope: whoever hosts them secures them.

## Assets

| asset | where it lives | why it matters |
|---|---|---|
| Source code in the project | The folder `anvil run` starts in | A session reads it and sends it to the model endpoint, and the model can change it. |
| Secrets on the machine | `.env` files, key and certificate files, SSH and cloud credentials, browser profiles, environment variables | A leaked credential reaches systems beyond the workstation. |
| The model endpoint key | One environment variable the policy names | It grants use of the model server. |
| The Entra access token | Memory, for the length of a session; the Azure CLI keeps the sign-in it comes from | It grants use of the Foundry resource until it expires. |
| The policy | `C:\ProgramData\anvil\policy.toml` | It is the organization's limit on every session. |
| Session logs | The folder the policy names in `[logs] dir` | They are the record of what happened, and they hold source code. |
| The workstation | Files and network the user's account can reach | A program Anvil starts runs with that account's rights. |

## Trust boundaries

```mermaid
flowchart LR
    admin([Administrator]) --> policy[("Policy file")]
    dev([Developer]) -- "requests, approvals" --> anvil
    policy --> anvil["Anvil"]
    anvil -- "file tools" --> project[("Project files<br/>untrusted content")]
    anvil -- "listed commands" --> child["Programs Anvil starts<br/>user's rights"]
    anvil -- "the policy's addresses" --> model["Model endpoint<br/>out of scope"]
    anvil -- "fixed arguments" --> az["Azure CLI<br/>with Entra sign-in"]
    anvil --> log[("Session log")]
```

| boundary | what crosses it | what Anvil enforces there |
|---|---|---|
| Anvil to the model endpoint | The request, file contents and command output; model output comes back | The policy's addresses only: one `host:port`, or the Foundry hosts built from the resource name for the routes in use (`NET-1`, `NET-12`). TLS except loopback, certificates always verified (`NET-13`), no redirects, a key or token only to its own address (`NET-2` to `NET-4`, `KEY-6`); redaction first (`RED-1`, `RED-2`). |
| Anvil to the Azure CLI | A request for an access token; the token comes back | With Entra sign-in only. A fixed program path outside the project, fixed arguments, a cleared environment; the token stays in memory and is redacted by value (`KEY-5`, `KEY-6`). |
| Model output to actions | Tool calls | Read tools only while a plan is written (`PERM-7`), a person's approval of the plan (`POL-9`) and of each change and command, shown as the call's own change and in full (`PERM-6`, `PERM-8`, `SH-16`, `FS-17`), the file boundary (`FS-1` to `FS-5`), the command list (`SH-1` to `SH-4`). |
| Project content to the model | File text, command output, the instruction file | Redaction and untrusted-data delimiters (`RED-1` to `RED-3`, `RED-6`, `RED-8`). |
| Project to Anvil | Files that look like configuration | None is read as configuration (`REPO-1`, `REPO-2`). |
| Anvil to the programs it starts | Environment and arguments | A cleared environment (`KEY-4`), listed programs only, checked arguments (`SH-2`, `SH-3`, `SH-13`, `SH-14`), and a git that prints no secret file (`SH-15`). |
| User to the policy | Flags, environment variables | A fixed path and an ownership check; the policy is required (`POL-1`, `POL-2`, `POL-4`). |
| Anvil to its log | Log lines | Redaction before every write (`LOG-12`), a hash chain (`LOG-1`), fail-closed writes (`LOG-5`), no file tool write to the folder (`FS-5`). |

## Actors and threats

### A hostile repository

A cloned repository tries to make Anvil act against the developer.

| threat | mitigation | residual risk |
|---|---|---|
| It ships files that configure Anvil, add a command, a network address or an approval. | Nothing in a repository is read as configuration or run (`REPO-1`, `REPO-2`). Its `.env` is never loaded (`KEY-1`). | None known. |
| Its instruction file or its source files carry instructions for the model. | The instruction file and every tool result are redacted and wrapped as untrusted data that content cannot close (`RED-6`, `RED-8`). The plan and each change still need a person (`POL-9`, `PERM-6`). | A model can follow injected text, and a person may approve the result. |
| A path, a junction or a short name leads a file tool outside the project or to a secret file. | Paths are judged by spelling, then resolved as Windows resolves them (`FS-1`, `FS-2`, `FS-9`, `FS-10`, `FS-13`); secret files are refused by name (`FS-3`); a path is checked, opened and checked again (`FS-16`). | A hard link is not detected: one inside the project to a file elsewhere, or to a secret file under an ordinary name, lets the file tools read and write that file. git does not create hard links on checkout; making one, or swapping a folder for a link in the instant between check and open, takes a program already running as the user. |
| Its git configuration or a planted program runs when an allowed command starts. | git runs no hook script, starts no program to sign or to check a signature, and refuses a repository that names a filter, an alias or a signing program (`SH-7`). A program inside the project never starts (`SH-13`). | An allowed build or test command runs the project's own code and reads the project's own configuration. That is its purpose, and nothing isolates it. |
| It holds committed secret files and has the model print them with an allowed git command. | `git diff`, `log`, `show` and `grep` leave the names on the secret list and in `[files] deny` out, and no argument may name a file object by itself (`SH-14`, `SH-15`). | A secret committed under a name on neither list is ordinary content. |
| Its `.gitignore` hides what a command changes from the check after the command. | Secret files and git directories are checked in ignored files and in dependency and build output folders too (`SH-10`). | A change to an ordinary ignored file, or inside a dependency or build output folder, is not reported. |

### A manipulated or mistaken model

The model asks for harmful tool calls, because it was misled by what it read or because it is wrong.

| threat | mitigation | residual risk |
|---|---|---|
| It changes or runs something before anyone agrees. | While a plan is written the write tools and the shell do not exist (`PERM-7`). Nothing is built before a person approves the plan (`POL-9`). | None known. |
| It writes outside the project, to the policy, to the log folder, or reads a secret file. | The file boundary and the protected paths hold whatever a person answers (`FS-1` to `FS-5`). | With approval it can write files in the project that other tools later run or trust: a workflow, a build script, a test, `CLAUDE.md`. |
| It runs a program to do damage or to send data out. | Commands are off by default (`SH-1`). Under an allowlist a command must start with a listed pattern's words, shells and network clients cannot be listed, and arguments are checked, also for variables the program would expand and for options that set configuration (`SH-2` to `SH-4`, `SH-14`). Each command asks unless the approved plan named it exactly (`PERM-6`, `PERM-8`). | An allowed program runs with the user's rights and is not sandboxed. A test command runs code the model wrote, which can read files and use the network, and a program reads its own configuration files, which the model can write with approval. Anvil sees only changes inside the project (`SH-10`). |
| It shows a person one thing and does another: an earlier diff, a command whose end is off screen or holds invisible characters, a plan entry that reaches another file through a link. | A prompt shows the change of its own call and says when there is no diff; yes is taken once the end was shown (`PERM-6`). Hidden characters and long runs of spaces are refused in commands and paths (`SH-16`, `FS-17`). A plan lists resolved paths, and an entry through a link goes back to the model (`PERM-8`, `PERM-9`). | A person can approve without reading. |
| It hides what it did. | Every tool call, decision and file change is a log line, a cancelled command included (`LOG-8`, `LOG-9`, `SH-9`), a change to a protected file by a command stops the task (`SH-10`), and the model cannot call `/undo` or write the log (`UNDO-3`, `FS-5`). | Detection is after the fact, and depends on someone reading the logs. The check after a command does not report changes to ignored files or in build output folders, or what a process the command left behind changes later. |
| The cheaper model, stuck, hands its work to the costlier one, or the planner acts in the build unasked. | Two failures in a row pause the build and a person chooses: keep going, the planner for this step, or stop. The planner then works under every rule of the build and still asks before each change (`MODEL-1`, `MODEL-3`). | A person can hand over step after step. Every hand-over is an `escalation` line in the log. |
| It loops and spends without end, or has a read tool load a very large file. | A session token limit, counted across both models, that ends the session (`POL-10`), three failed test runs for each task (`SH-12`), a time limit for each command (`SH-9`), a size above which a file is read by range only and not searched (`FS-15`). | A session can spend its whole limit. |

### A hostile model server response

The model server is compromised, or something answers in its place.

| threat | mitigation | residual risk |
|---|---|---|
| It redirects Anvil, with the key, to another host. | Redirects are never followed and the key goes only to its own `host:port` (`NET-2`, `NET-4`). | None known. |
| It is impersonated on the network. | TLS for every endpoint that is not loopback; the policy can name the certificate authorities and a client certificate (`NET-3`, `NET-6`). | The TLS library is not FIPS-validated ([CONTROLS.md](CONTROLS.md)). |
| A program left running outlives the session. | Anvil joins a kill-on-close Job Object before it starts anything, so every started program ends with Anvil (`SH-18`). | A program that leaves the job through a service or a scheduled task is outside Anvil's reach. |
| It echoes the key or a secret in an error. | The error body is redacted before it is kept or shown (`KEY-2`). | Only known secret shapes are recognised. |
| It returns harmful tool calls. | They pass every check a model's calls pass, above. | Everything a session reads has been sent to that server. A breached server has it. |

### A curious local user

The developer, or someone at the developer's account, wants Anvil to do more than the policy allows, or to leave no trace.

| threat | mitigation | residual risk |
|---|---|---|
| They point Anvil at another policy or loosen it. | The path is fixed, no flag or variable moves it, and a file they can change is refused (`POL-1`, `POL-2`, `ENV-1`). | A local administrator can replace the policy. It binds users without administrator rights. |
| They run a session without a record. | A session whose log cannot be created does not start, and a failed write stops it (`LOG-5`). | One tool call can run and then fail to log; nothing runs after it. |
| They alter a log afterwards. | An edited, removed or reordered line is detected, and so are lines added after the end of a session and a log renamed for another user or session (`LOG-1`, `LOG-2`). | The hashes use no key. Someone who can rewrite the file can recompute them, or cut lines from the end. A log folder where users can add files but not change them covers that ([SETUP.md](SETUP.md)). |
| They read source or secrets in other users' logs. | Text is redacted before it is logged (`LOG-12`). | Anvil sets no access list on logs; the folder's access list decides who reads them. |
| They approve carelessly. | Nothing approves in advance, an answer covers one file or one exact command and ends with the task (`PERM-3`), and the command list and the protected files hold whatever is answered (`SH-4`, `FS-5`). | A person can approve a harmful change or a harmful listed command. Review of the resulting diff is the backstop. |

### A compromised dependency

A crate Anvil depends on, a build action or a released binary is tampered with.

| threat | mitigation | residual risk |
|---|---|---|
| A build action or a workflow is changed to publish something else. | Actions are pinned to commits and workflows hold least-privilege permissions (`SUP-1`, `SUP-2`). | The pinned actions themselves are trusted. |
| A dependency changes under the build. | Releases build with `--locked` from a version tag (`SUP-3`). `cargo deny` fails CI on a known advisory, an unlisted license, a banned crate or a source other than crates.io; it is a CI check, not a test. | A malicious crate version that has no advisory yet is not caught. |
| A binary is replaced after the build. | The release workflow writes checksums, an SBOM and a provenance attestation (`SUP-4`); [SETUP.md](SETUP.md) shows how to verify them. | Binaries are not code-signed. Verification depends on the administrator doing it. |
| A dependency opens its own network connection. | Only `net.rs` builds an HTTP client and no other crate may depend on one (`NET-7`). | The scan covers Anvil's own code and manifests, not what a dependency does at run time. |

## OWASP Top 10 for Agentic Applications 2026

Source: OWASP Gen AI Security Project, Agentic Security Initiative, "OWASP Top 10 For Agentic Applications 2026", Version 2026, December 2025, licensed CC BY-SA 4.0, <https://genai.owasp.org/resource/owasp-top-10-for-agentic-applications-for-2026/>. The identifiers and names are copied from that document. The table has a row for each entry that applies to a tool with one model and one conversation.

| OWASP entry | where this page covers it | main residual risk |
|---|---|---|
| ASI01: Agent Goal Hijack | A hostile repository; a manipulated or mistaken model (`RED-6`, `RED-8`, `POL-9`) | A model can follow injected text. |
| ASI02: Tool Misuse and Exploitation | A manipulated or mistaken model (`PERM-7`, `FS-1` to `FS-5`, `SH-1` to `SH-4`, `NET-1`) | An allowed program is not sandboxed. |
| ASI03: Identity and Privilege Abuse | Keys and child processes (`KEY-4`, `NET-4`, `FS-3`) | Commands run with the developer's own identity; log records name the user from the environment. |
| ASI04: Agentic Supply Chain Vulnerabilities | A compromised dependency (`SUP-1` to `SUP-4`, `NET-11`, `REPO-1`) | Binaries are not code-signed. |
| ASI05: Unexpected Code Execution (RCE) | A manipulated or mistaken model; a hostile repository (`SH-1` to `SH-4`, `SH-7`, `SH-13`) | Build and test commands run code the model can write. |
| ASI06: Memory & Context Poisoning | Anvil keeps nothing between sessions (`DATA-1`); the instruction file is untrusted data in every session (`RED-8`) | With approval the model can write `CLAUDE.md`, which the next session reads. |
| ASI08: Cascading Failures | Limits and fail-closed writes (`POL-10`, `SH-12`, `LOG-5`) | A wrong change can still be merged. |
| ASI09: Human-Agent Trust Exploitation | A curious local user, careless approval (`POL-9`, `PERM-3`, `SH-4`, `FS-5`) | A person can approve a harmful action in good faith. |
| ASI10: Rogue Agents | The policy the model cannot change and the log (`FS-5`, `POL-1` to `POL-4`, `LOG-1`, `LOG-5`, `LOG-8`) | Detection is after the fact. |

## What this model does not cover

- The model server's own security: network exposure, authentication, what it keeps of the prompts it receives, patching.
- An attacker who already controls the developer's Windows account. They can run any program without Anvil.
- The correctness and security of the code the model writes. Review it like any other change.
