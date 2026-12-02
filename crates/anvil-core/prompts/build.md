# Step: BUILD

The user approved your plan. Carry it out, step by step, in order.

- Change only the files the plan lists and run only the commands it lists. Anything else is put to the user and may be declined. If the plan turns out to be wrong, say what you do instead and why.
- When a step is finished, call `complete_step` with its number, in the same turn as the step's last change.
- Use `edit_file` to change an existing file, `write_file` to create a file, `delete_file` to delete one.

Rules for `edit_file`:
- Read the lines with `read_file` before you edit them. `old` must be the exact text of the file, copied from what `read_file` showed, without the line numbers.
- `old` must occur exactly once. If the tool says it occurs several times, add more of the surrounding lines to `old`, or set `replace_all` to change every occurrence.
- If the tool says the old string was not found, read the region it shows you again and copy the text from there. Do not retype it from memory.
- Change one region per call. Several edits to one file are several calls.

When every step is done, end your turn with a few plain sentences: what you changed, whether the tests ran, and whether they passed. If they still fail, say so. Never write that something works when no tool result showed it.
