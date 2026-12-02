# Using Anvil

The commands, the full-screen UI, workers and rules. README.md has the quick start; SECURITY.md has what each feature may touch.

## Configuration

Build from source with the Rust toolchain named in `rust-toolchain.toml`:

```sh
git clone https://github.com/EliFebres/anvil
cd anvil
cargo build --release --locked      # target/release/anvil
```

`anvil setup --endpoint <url> [--model <id>] [--key-env <NAME>]` reads the server's model list, writes one `endpoint` provider with the context size the server reports, and uses it for every role. The key is read from the environment or `~/.anvil/.env`, never from a configuration file or the repository. A non-loopback endpoint must use https unless you list its host in `[network] allow_http_hosts` (unmanaged only). The written `~/.anvil/config.toml` looks like this:

```toml
[providers.endpoint]
protocol = "openai"
base_url = "https://models.internal.example/v1"
api_key_env = "ANVIL_ENDPOINT_KEY"
model = "<model name as served>"
context_window = 131072
supports_tools = true
supports_reasoning = false

[roles]
coder = "endpoint"
summarizer = "endpoint"
```

A hosted API is a configuration option, never a default. It is configured the same way, with `protocol = "anthropic"` or `"openai"`; under a managed policy its host must be in `[network] allowed_hosts`:

```toml
[providers.anthropic]
protocol = "anthropic"
base_url = "https://api.anthropic.com/v1"
api_key_env = "ANTHROPIC_API_KEY"
model = "<model id>"
context_window = 200000
supports_tools = true
supports_reasoning = true
```

`[roles]` may also name a `reviewer`, a `planner` and a `worker`, each a provider above; each falls back to the coder.

The first session in a repository that ships hooks, MCP servers, skills, commands, agents or instruction files asks whether to trust that content; until you do, none of it loads. A repository's own `.anvil/config.toml` can only add rules that refuse calls or make them ask.

## Basic use

Work on a task in any repository:

```sh
cd ~/some-project
anvil run "add a --json flag to the list command"
```

Scripts and CI get the line renderer automatically:

```sh
anvil --yes run "bump the dependencies" > answer.txt
```

## The CLI

| command | what happens |
|---|---|
| `anvil run <task>` | One task through the state machine: `plan` (you approve the plan, which ends with a `Check:` command) → `build` → `verify` (your rules, the project's checks and the plan's check, with no model turn) → `review` (a second model, which sees the check output). A project with no check command at all is reviewed first and then verified by the model. Exit code 0 when done, 2 when incomplete. |
| `anvil --yes ...` | Unattended: approve the plan, allow every asked tool call, keep every proposed memory. Deny rules, the shell mode and the deny categories still apply. Uses the line renderer, which is also chosen when a standard stream is not a terminal. |

### The full-screen UI

`anvil run` opens a full-screen terminal UI: a scrolling transcript, a status line (state, model, permission mode, tokens, cost, context used, elapsed time) and a multi-line input with history and Tab completion of slash commands. Shift+Enter, Alt+Enter or Ctrl+J insert a line break; Ctrl+C cancels the turn, twice quits; `?` on an empty input lists the keys.

State lives under `~/.anvil/` in plain files you can edit. Besides the three below, it holds your trust decisions (`trust.toml`), the rules an `always` answer saved (`permissions/`), MCP listing approvals (`mcp-approvals.toml`) and skills for every project (`skills/`); the files table in [SECURITY.md](../SECURITY.md) lists each with what it holds.

- **Rules** (`rules.toml`): standing coding rules. They enter the system prompt, the reviewer reports a violation as a note that cites the rule id (a note never sends the work back), and a rule with a `check` runs against the session's changed files in `verify`, where a failure does. Edit the file by hand.
- **Memory** (`memory/`): one fact per line in `tooling.md`, `workflow.md` and `projects/<repo>.md`, loaded under a token cap. At the end of a session the summarizer proposes new facts and you keep or drop each one. A run that finished with no reviewer rejection, no failed check and a diff under 50 lines has nothing new to teach, so it skips that turn and says so; `[memory] always_summarize = true` runs it every time.
- **Usage records** (the project's `.anvil/usage/<date>.jsonl`, with a copy in `~/.anvil/usage/`): content-free records of every session. They never leave the machine.

### Workers

The `delegate` tool hands a piece of work to a subagent with its own conversation, so a broad search or an independent step does not fill the main one. Two agents ship with anvil and need no files in the project:

- `explore` has the read-only tools and returns a short answer with file paths and line numbers.
- `implement` has the write tools and the shell, under the same permission rules and prompts as the session (`permissions: inherit` in its definition), takes one self-contained step and returns what it changed.

Both run on the `worker` role, which is optional in `[roles]` and falls back to the coder; an agent definition's `model:` may name `worker`, `planner`, `coder` or a provider. A file of the same name in the project's or your own `.claude/agents/` replaces a built-in one.

Several `delegate` calls in one turn run at the same time, at most four, when the agent can only read; calls to an agent that may write run one after another, and while planning such a call is refused. Delegated turns appear under `worker` in the session's totals and draw on the same session budget. The Plan and Build prompts say when delegation pays for itself; `[prompt] delegate_guidance = false` removes that guidance.

### Rules

**Rules by relevance.** Each rule lists the `languages` it applies to. A session sends the coder and the reviewer only the rules for languages present in the project (from file extensions, honoring `.gitignore`, at most 5,000 files), plus every `*` rule and any rule for a language anvil cannot detect. An empty project has no languages yet, so it gets every rule. A Python-only rule stays out of a Rust-only project; the prompt is otherwise unchanged. The reviewer uses the project's languages too, since the changed files are not known when the prompt is built.

Other commands: `anvil setup` (write the configuration and the key file), `anvil doctor` (keys, providers, tools; `--egress` lists every destination anvil's HTTP client can reach), `anvil policy check <file>` (validate a managed policy) and `anvil audit verify <session id or file>` (check an audit log's hash chain).
