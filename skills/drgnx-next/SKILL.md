---
name: drgnx-next
description: Use when you start work, after a compaction, or when you do not know what to do next in a drgnx project
---

# What is next

Call `work_next`. It answers from the hub's records, so the answer is the same after a compaction:

- `task` and `stage`: what you work on and where it stands;
- `gate_waiting`: the gate the stage needs before it ends (the hub meets it from its own runs, never from your words);
- `last_run`: the hub's last run record of the task;
- `skill`: the skill of the stage (`drgnx-plan`, `drgnx-build`, `drgnx-debug`, `drgnx-review`, `drgnx-finish`);
- `brief`: the task's text, the tasks it depends on and the rulings that touch it.

Load the skill `work_next` names and follow it. When `work_next` names no task, stop and say so: do not choose one.

If the hub refuses a call, read the refusal: it names the gate or the rule. Do not look for another way round it.
