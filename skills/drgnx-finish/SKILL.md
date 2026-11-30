---
name: drgnx-finish
description: Use when a task is in its final review or finish stage and the branch is ready to merge
---

# Finish

1. Check that no finding is open and that the hub has a green run at the head of the branch (the gates
   `findings_closed` and `branch_green`).
2. Do the final review of the whole branch, not only the last round.
3. The hub queues the merge when the task leaves final review. You do not merge, push or tag.
4. Record what the next agent would otherwise find out again with `note_add` and `memory_write`.

If a gate is not met, `work_next` names it. Run the harness's check; do not report the gate as met.
