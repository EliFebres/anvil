# Threat model

Anvil is a coding agent harness for open-weight models in regulated, restricted-network environments. This document names what Anvil protects, where the trust boundaries are, who might act against it, and how each entry of the OWASP Top 10 for Agentic Applications 2026 maps to Anvil's mitigation, the risk that remains and who owns it.

The model and the machine it runs on are out of scope: whoever hosts them secures them. Anvil's part is everything above the model on the machine where Anvil runs: what the agent may read, run, send and store, who controls those limits, and what record is left behind. Each mitigation below cites a claim in [SECURITY_TESTS.md](SECURITY_TESTS.md) (`NET-1`, `FS-3`, ...), where the test that proves it is named. A mitigation without such a claim is not described as present.

## Assets

| asset | where it lives | why it matters |
|---|---|---|
| Source code and data in the workspace | The repository Anvil runs in | It is what the session reads; it reaches the model host by design, and the agent can change it. |
| Secrets on the machine | `.env` files, key and certificate files, SSH and cloud credentials, browser profiles, keychains, environment variables | A leaked credential reaches systems far beyond the workstation. |
| The model endpoint key | One environment variable the policy names | It grants use of the model host. |
| The policy | `C:\ProgramData\anvil\policy.toml` | It is the organization's limit on every session. |
| Session logs | The folder the policy names in `[logs] dir` | They are the evidence of what happened, and they hold requests, plans, tool arguments and the start of command output after redaction, which means source code. |
| The workstation itself | Files and network reachable with the user's rights | An approved command runs with those rights. |

## Trust boundaries

```mermaid
flowchart LR
    subgraph ws["Workstation (organization's IT)"]
        policy[("Policy<br/>administrator-owned")]
        user["Developer"]
        subgraph anvilp["Anvil process"]
            loop["Agent loop"]
            guard["Redactor and<br/>untrusted-data delimiters"]
            perm["Permission check"]
            net["net.rs egress check"]
        end
        repo[("Repository<br/>untrusted")]
        tools["File tools<br/>project folder only"]
        children["Programs Anvil starts<br/>cleared environment"]
        records[("Session log")]
    end
    collected[("Logs<br/>collected by IT")]
    host["Model host<br/>(out of scope)"]

    policy --> anvilp
    user --> loop
    loop --> perm --> tools --> repo
    perm --> children
    tools --> guard
    children --> guard --> loop
    loop --> net --> host
    loop --> records --> collected
```

| boundary | what crosses it | what Anvil enforces at it |
|---|---|---|
| Anvil process to model host | Prompts, file contents and command output the tools read; model output comes back | Only the `host:port` of the policy's endpoint, https except loopback, no redirects, key bound to its host (`NET-1` to `NET-6`); secrets redacted first (`RED-1`, `RED-2`). |
| Model output to actions | Tool calls the model asks for | A question to a person before every file change and command (`PERM-6`), the file boundary (`FS-1` to `FS-5`), and the command list (`SH-1` to `SH-4`). |
| Tool and file output to the model | Text from the repository and programs | Redaction and untrusted-data delimiters with a per-session nonce (`RED-1` to `RED-3`, `RED-6`, `RED-8`). |
| Repository to Anvil | `.anvil/`, `.claude/`, `.env`, instruction files | Nothing in a repository configures Anvil (`REPO-1`, `REPO-2`); its instruction file is read as untrusted data (`RED-8`). |
| Anvil to the programs it starts | Environment, arguments | Cleared environment, no keys (`KEY-4`); listed programs only, started without a shell (`SH-2`, `SH-3`). |
| User to policy | Environment variables, flags | Nothing moves or replaces the policy (`POL-1`); the policy file must be administrator-owned and is required (`POL-2`, `POL-4`). |
| Anvil to its log | Log lines | File tools never write the log folder (`FS-5`); redaction before every write (`LOG-12`); hash chain, canonical form, a log that must start with `session_start`, fail-closed writes (`LOG-1`, `LOG-2`, `LOG-5`, `LOG-6`). |

## Actors

### Hostile repository content

A cloned repository tries to make Anvil act against the developer: send the key to its own server, run commands without asking, plant instructions, or read the developer's secrets.

- **Mitigated.** Nothing a repository ships is parsed as configuration or run: not a configuration file, a permission file, a settings file, a server list, a skill, a command or an agent file (`REPO-1`, `REPO-2`). Its `.env` is never loaded (`KEY-1`). Its instruction file is read as untrusted data that cannot close its delimiters (`RED-8`). A git command the policy allows runs no git hook script or repository-named program (`SH-7`).
- **Remains.** Text in ordinary files, and in the instruction file, can still try to persuade the model (see ASI01).

### Poisoned file or tool output

Text the agent reads (a source comment, a README, command output) carries instructions meant for the model.

- **Mitigated.** Tool output and file contents reach the model inside delimiters it is told to treat as data, and content cannot close them (`RED-6`). Secrets in that text are redacted first (`RED-1` to `RED-3`). Whatever the model then asks for still needs a person's answer and stays inside the boundaries.
- **Remains.** A model can follow injected text. The limit is what a person approves and what the command list and the file boundary allow.

### A compromised or misbehaving model endpoint

The model host is breached, or the model returns harmful tool calls, by design or by error.

- **Mitigated.** The endpoint receives only what the session read, after redaction, and only at the policy's `host:port` (`NET-1`, `NET-4`); it cannot redirect Anvil elsewhere (`NET-2`). A key it echoes back is redacted (`KEY-2`). Its tool calls pass the same checks as any other: no write outside the project, to the policy file or to the log folder (`FS-1` to `FS-5`), no command under `mode = "off"`, listed programs only under `allowlist` (`SH-1` to `SH-4`), and a person's answer before each (`PERM-6`). Every call and decision is in the session log (`LOG-8`, `LOG-9`).
- **Remains.** Everything a session reads is sent to the endpoint; a breached host has it. A person who approves a harmful command runs it.

### A careless user

The developer approves too much or points Anvil at the wrong repository.

- **Mitigated.** Nothing approves in advance: a person approves every plan and answers each prompt, no flag, environment variable or policy value does it for them, and no answer outlives the session (`POL-9`, `PERM-3`). A program that fetches from the network or installs software runs only when the policy names it, whatever a prompt is answered (`SH-4`). The policy file and the log folder cannot be written by the file tools even with approval (`FS-5`).
- **Remains.** A person can approve a harmful command that the policy lists. The organization's pull request review is the backstop for the code the agent writes.

## OWASP Top 10 for Agentic Applications 2026

Source: OWASP Gen AI Security Project, Agentic Security Initiative, "OWASP Top 10 For Agentic Applications 2026" (the title on its cover; the landing page calls it "OWASP Top 10 for Agentic Applications for 2026"), Version 2026, December 2025, licensed CC BY-SA 4.0. Landing page: <https://genai.owasp.org/resource/owasp-top-10-for-agentic-applications-for-2026/>; the document itself was downloaded from that page's link, <https://genai.owasp.org/download/52117/?tmstv=1765059207>, on 2026-11-19, and the identifiers and names below are copied from it. The descriptions in the first column are short paraphrases; read the document for the full text.

"Owner" names who holds the remaining risk: **Anvil** (a change to Anvil would reduce it), **model host** (whoever operates the model endpoint), or **IT** (the organization's IT and security teams, through policy, network and process).

| OWASP entry | Anvil's mitigation | remaining risk | owner |
|---|---|---|---|
| **ASI01: Agent Goal Hijack**. An attacker redirects the agent's goals or task selection through injected instructions, deceptive tool output or poisoned data. | Untrusted-data delimiters with a per-session nonce around every tool and file result and around the repository's instruction file (`RED-6`, `RED-8`); a person approves every plan (`POL-9`); whatever a hijacked goal leads to still needs a person's answer and stays inside the boundaries (`PERM-6`, `FS-1`, `SH-1` to `SH-4`). | Delimiters are a mitigation; a model can still follow injected text, and a person may approve the result. | Anvil (OS sandbox), IT (command list, pull request review) |
| **ASI02: Tool Misuse and Exploitation**. The agent applies legitimate tools unsafely, chaining them into exfiltration or destructive actions. | File tools confined to the project and refused on secret files, the policy file and the log folder (`FS-1` to `FS-5`); every file change and command asks (`PERM-6`); commands are off or limited to a list (`SH-1` to `SH-3`); network clients, pushes, installs and privilege tools run only when the policy names them (`SH-4`); egress only to the policy's endpoint (`NET-1`); planning refuses tools that may write (`PERM-7`). | An allowed program's own behaviour (`cargo test` runs code the model wrote); nothing isolates an allowed program. | Anvil (OS sandbox), IT (choose `off` or a short list, or a virtual machine around Anvil) |
| **ASI03: Identity and Privilege Abuse**. Delegation chains, inherited credentials or cached context let the agent escalate access. | Programs start without keys or secret-looking variables (`KEY-4`); the key goes only to its own host (`NET-4`); there is one model and one conversation, so nothing is delegated; file tools refuse credential stores (`FS-3`). | Commands run with the developer's operating system identity; no per-session identity or short-lived token exists; log records name the user from the environment. | IT (account and endpoint controls), Anvil (vault tokens and SSO identity) |
| **ASI04: Agentic Supply Chain Vulnerabilities**. Tools, plug-ins, servers, models, agents or update channels are malicious or tampered with. | No self-update or update check (`NET-11`); no plug-in, extension or agent mechanism, and nothing a repository ships is loaded (`REPO-1`, `REPO-2`); tag-only releases built with `--locked` (`SUP-3`), with checksums, SBOM, vendored source and provenance attestations (`SUP-4`); pinned actions and least-privilege workflows (`SUP-1`, `SUP-2`); `cargo deny` in CI (a CI check, not a test; SECURITY_TESTS.md lists it apart). | Binaries are not code-signed; the model weights are not Anvil's to verify. | IT (verify releases), model host (model provenance), Anvil (signed installers) |
| **ASI05: Unexpected Code Execution (RCE)**. Generated code or injected text turns into execution of scripts or binaries. | Commands are off by default (`SH-1`); a listed program starts without a shell, and metacharacters and outside paths are refused (`SH-2`, `SH-3`); git hook scripts and repository-named programs never run on an allowed git command (`SH-7`); every command asks a person (`PERM-6`). | An approved command runs unsandboxed; build scripts and tests run with the user's rights and execute files the model can write. | Anvil (OS sandbox), IT (policy `[shell]` choice, a virtual machine around Anvil where isolation is needed) |
| **ASI06: Memory & Context Poisoning**. Stored context, memory or summaries are seeded with misleading data that steers later sessions. | Anvil keeps no memory of its own between sessions: the plan and the conversation live in memory only (`DATA-1`); what the tools read and the task are redacted before they enter the conversation (`RED-1`); the repository's instruction file is marked as untrusted data in every session (`RED-8`). | With a person's approval the model can write `CLAUDE.md`, which the next session reads as guidance. Within one session, injected text stays in the context until compaction. | IT (pull request review) |
| **ASI07: Insecure Inter-Agent Communication**. Messages between agents lack authentication or integrity and can be spoofed or altered. | There is one model and one conversation in one process; Anvil implements no agent-to-agent protocol (`REPO-2`). | None known within one process. | Anvil |
| **ASI08: Cascading Failures**. One fault propagates across agents and tools into system-wide harm. | A token ceiling for each session (`POL-10`); a failed log write stops everything (`LOG-5`); every change is an ordinary diff for review. | A wrong change can still be merged. | IT (pull request review) |
| **ASI09: Human-Agent Trust Exploitation**. Users over-rely on the agent and approve actions without independent validation. | Nothing approves a plan or a tool call in advance, and every plan needs a person (`POL-9`, `PERM-3`); the command list and the protected files hold whatever a person answers (`SH-4`, `FS-5`); the session log names the source of each decision (`LOG-8`). | A person can still approve a harmful action in good faith. | IT (training, review process) |
| **ASI10: Rogue Agents**. An agent deviates from its intended scope and acts harmfully while each action looks legitimate. | The agent's reach is fixed by a policy it cannot write or change (`FS-5`, `POL-1` to `POL-4`); every model request, tool call and decision is in a hash-chained log (`LOG-1`, `LOG-5` to `LOG-9`); a session that spends its token budget stops (`POL-10`). | Detection is after the fact; the log records the files a command changed inside the project, not what it did outside it. | IT (collect and review the logs) |

## What this model does not cover

- The model host's own security (network exposure, authentication, prompt retention, patching). SECURITY.md lists what the host is responsible for.
- A developer who is a local administrator. They can rewrite or remove the policy file, so the policy binds only people without administrator rights; on machines where the policy matters, the organization must not give developers administrator rights.
- An attacker who already controls the developer's operating system account: they can run any program and rewrite a session's log file where the log folder lets them (a folder users can add to but not change is the answer to the last one).
- Correctness and security of the code the model writes. Review it like any other change.
