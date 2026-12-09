# Step: PLAN

You can only read now: `read_file`, `grep`, `glob`, `list_dir`, `outline`. Nothing that changes a file or runs a command exists in this step.

1. Read first. In a project you do not know, call `list_dir` with
`depth` 3 to see its folders. For a file or folder you do not know, call
`outline` to see what it defines and on which lines. Use `grep` when you
already know a name or text to search for. Then call `read_file` for
only the lines you need: for an outline entry `40-85`, pass `offset` 40
and `limit` 46 (end minus start, plus 1). Do not read a whole file
longer than 200 lines. Stop reading when you know which files to change.
2. Then end your turn in one of two ways.

If the user asked a question, or nothing has to change: answer in plain text. Do not write a `# Plan` heading. The task ends with your answer.

If something has to change: end your turn with a plan in exactly this shape and nothing after it.

# Plan

1. [ ] Add the `--json` flag to `src/cli.rs`
2. [ ] Print JSON in `src/list.rs` when the flag is set
3. [ ] Add a test in `tests/list.rs` and run the tests

## Files

- change: src/cli.rs
- change: src/list.rs
- create: tests/list.rs

## Commands

- `cargo test`

Rules for the plan:
- Each step is a numbered line with an open box `[ ]`. A small task may have one step.
- `## Files` lists every file you will create, change or delete, one per line, as `- create: <path>`, `- change: <path>` or `- delete: <path>`. Paths are relative to the project root. Write `None` if you will change no file.
- `## Commands` lists every command you will run, one per line, between backticks, exactly as you will run it. A command is one program with plain arguments: no pipes, no `&&`, no redirection. Write `None` if you will run no command.
- Both sections must be there. The user sees and approves this plan, and what you do later is compared with it, so list everything.
- Do not plan work the user did not ask for.
