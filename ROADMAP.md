# Roadmap

What Anvil does not do, and may do in a later version. Nothing here is built, and nothing here is promised. [SECURITY.md](SECURITY.md) says what the present version cannot do and what an organization provides in its place.

| item | what it would add | what stands in for it now |
|---|---|---|
| Code signing | A publisher signature on `anvil.exe`, so Windows and application control policies can identify the publisher. | `SHA256SUMS` and a build provenance attestation with each release ([docs/SETUP.md](docs/SETUP.md)). |
| MSI and Intune packaging | An installer that places the binary, the policy and the log folder with their permissions, for deployment through Intune. | The manual steps in [docs/SETUP.md](docs/SETUP.md), which a deployment script can carry out. |
| A setup wizard for Microsoft Foundry | `anvil setup` questions for the resource, sign-in and the two deployments. | [policy.foundry.example.toml](policy.foundry.example.toml), validated with `anvil check <file>`. |
| Log shipping to a SIEM | Sending session logs to a collector as they are written. | Logs are plain JSON lines in one folder; the organization's own agent collects them ([docs/LOG_FORMAT.md](docs/LOG_FORMAT.md)). |
| Cryptographic log signing | A signature over each log, so a log rewritten whole or cut short is detected without relying on folder permissions. | The hash chain, which detects an edited, removed or reordered line, and an append-only log folder. |
| Sandboxing started programs | Starting each allowed program in an AppContainer or under a restricted token, so it cannot reach outside the project or use the network. | The command allowlist, the argument rules, approval of each command, and the check of what a command changed. A started program has the user's rights. |
| Linux and macOS | Builds for other operating systems. | Anvil runs on 64-bit Windows only. |
