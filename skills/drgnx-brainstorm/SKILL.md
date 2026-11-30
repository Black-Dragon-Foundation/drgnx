---
name: drgnx-brainstorm
description: Use when a task is in its brainstorm or spec stage and the design is not settled
---

# Brainstorm and spec

1. Read the task with `task_read` and what it touches with the search tools.
2. Ask the user what you cannot decide from the code, with `ask_user`. One question at a time; give choices.
3. Write the spec with `records_write` (kind `spec`). Only the user approves it: the gate `spec_approved` is the hub's
   record of that approval. Do not write "approved" yourself.
4. When the user has approved the spec, call `work_next` again.

Stop and ask when the spec and the code disagree. Do not pick the side that is easier.
