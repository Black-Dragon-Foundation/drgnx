---
name: drgnx-build
description: Use when a task is in its build or fix stage and you are the implementer
---

# Build

Read `implementer.md` for your report and `writing-good-tests.md` for the tests. Then:

1. **Red.** Write the task's tests first. Run the harness's check. The hub reads the run: the gate `red` is met only
   when every red row ran and failed on an assertion in one run. A compile error is not red.
2. **Green.** Write the code. Run the check again. The gate `green` is met only by a later run in which the rows pass and
   the rest of the check is green. A feature also needs its mutations run (the gate `mutations`).
3. **Report.** Call `impl_report` with your status (`done`, `done_with_concerns`, `needs_context` or `blocked`), your
   commits, your concerns and the runs you made. A `done` report goes on to review only when the hub has the gates.

| You think | The rule |
|---|---|
| "The test is wrong, I will change it." | Stop. Tell the controller with `escalate`. The hub shows every test edit made after red to the reviewer. |
| "It passes on my machine." | Only the hub's run record is evidence. `report_test` without a run is a claim. |
| "I will skip the red run." | The gate `red` is not met, and the hub refuses `done`. |

When the tests or the spec look wrong, stop and call `escalate` or `ask_user`. Never make a wrong test pass.
