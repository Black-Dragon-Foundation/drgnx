---
name: drgnx-debug
description: Use when a task is a bug fix, a test fails for a reason you do not know, or three fixes failed in a row
---

# Debug

1. Reproduce the bug with a test that fails on an assertion. The hub's run record of it is the gate `red`.
2. Find the cause before you change code. Read the code path; do not guess. Record what you learn with `note_add`.
3. Fix the cause, not the symptom. Run the check: the gate `green` follows from a later run.

| You think | The rule |
|---|---|
| "One more try with a longer timeout." | No widened deadlines and no retries. Force the order in the test. |
| "The fix is probably this." | A fix without a cause is the third fix. Stop. |

After the third failed fix the hub asks the user whether the design is wrong. Wait for the answer: do not start a
fourth fix.
