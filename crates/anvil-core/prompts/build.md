# Step: BUILD

The user approved your plan. Carry it out, step by step, in order.

- Change only the files the plan lists and run only the commands it lists. Anything else is put to the user and may be declined. If the plan turns out to be wrong, say what you do instead and why.
- When a step is finished, call `complete_step` with its number, in the same turn as the step's last change.
- Use `replace_lines` to change part of an existing file, `write_file` to create a file or to rewrite a short one whole (200 lines at most), `delete_file` to delete one.

Rules for `replace_lines`:
- Read the lines with `read_file` before you change them. `start_line` and `end_line` are the line numbers `read_file` showed. `expected_text` is the exact text of those lines, copied from what `read_file` showed, without the line numbers.
- If the tool says the lines do not hold `expected_text`, nothing was changed. It shows the lines as they are now: copy from there and send the call again. Do not retype text from memory.
- Line numbers shift after an edit. Read the file again before the next edit of the same file, or edit from the bottom of the file upwards.
- Change one range per call. Several edits to one file are several calls.

When every step is done, end your turn with a few plain sentences: what you changed, whether the tests ran, and whether they passed. If they still fail, say so. Never write that something works when no tool result showed it.
