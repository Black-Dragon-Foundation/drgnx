---
name: drgnx-build
description: Use when a task is in its build or fix stage, as its implementer or as the controller that sends tasks to implementers, or before you write any product code for a task
---

# Build

Two roles use this skill:
- **The controller** sends each task to an implementer, reads the reports and starts the reviews. It does not write the
  product code.
- **The implementer** does one task: red, then green, then the report. If you are an implementer, read
  `implementer.md` in this folder first, and `writing-good-tests.md` before you write a test.

One agent can have both roles for a small task. Then do the implementer's part, and give the review to a
reviewer that did not write the code (`drgnx-review`).

## The law

No product code without a test that failed first.

If you did not see the test fail, you do not know that it tests the right thing. Code that you wrote before its test:
delete it and start again from the test. Do not keep it as a reference. Do not adapt it.

## The evidence is the hub's

The hub reads its own run records. Your words are not evidence.
- Run the project's check in the task's worktree. The hub writes a run record for each check and links it to the task
  by the worktree.
- A bare test command on your own machine writes no run record. The gates do not see it.
- `work op=report_test` without the id of a run record is only a claim. No gate reads it.
- The gate red is met only by one run in which each red row ran and failed on an assertion. A build error is not red.
  A test that did not run is not red. A compile error counts only for a row that the plan marks `(red: compile)`.
- The gate green is met only by a later run, at a later tree, in which the same rows pass and the rest of the check is
  green.
- The gate mutations is met only when, for each mutation of the plan, a run shows its row failed.

## The implementer's cycle

1. **Read.** Call `work op=next` with the task's id. Read the brief: the task, its interfaces, its dependencies and the
   rulings. Ask your questions now, before any code.
2. **Red.** Write the tests of the red rows, and a stub for each new API that compiles and gives a wrong value. Run the
   check with a filter that names exactly the red rows. Each named test must fail on an assertion, for the reason that
   you expect. Commit.
3. **Look at the red.** Read each failure message. If a test passed, it tests behaviour that exists: fix the test. If a
   test did not compile or did not run, it is not red: fix it and run again.
4. **Green.** Write the minimum code that makes the rows pass. Do not add features. Do not change code outside the
   task. Run the check again. The rows and the rest of the check must pass, with no new warnings.
5. **Mutations.** For a feature, do the plan's mutations in one temporary commit. Run the rows that each one must turn
   red. Each must fail. Then revert the commit.
6. **Clean up.** Remove duplicates and make the names better. The check stays green.
7. **Report.** Call `work op=report_edit` with the files you changed. Call `work op=impl_report` with your status, your commits, your
   concerns and the ids of your run records.

The hub sends a `done` report to review only when it has the gates. If it refuses `done`, read the gate that it names.
Do the work that meets the gate. Do not argue with the refusal.

## The report status

| Status | When |
|---|---|
| done | The task is complete and the gates are met. |
| `done_with_concerns` | The task is complete, but you doubt part of it. Write each doubt. |
| `needs_context` | The brief does not give what you need. Write what you need. |
| blocked | You cannot complete the task. Write what you tried and what stops you. |

Never send work that you are not sure of as done.

## The controller's loop

1. Call `work op=plan` for the tasks, their dependencies and their state. Call `work op=status` for other plans.
2. For each task that is ready, first look for an implementer of your session that knows its files, also a finished one,
   and send it the task (`drgnx-agents`). Start a new one with your harness's subagent tool only when there is none, or
   when it is busy or its context is nearly full. Give it `implementer.md`, the task's id and the worktree. Do not paste the plan or the history of other tasks. The brief from the hub is the
   requirement.
3. Record the dispatch with `work op=dispatch`: the task, the implementer's session id, the model tier and the round (0 for the
   first build). The hub refuses a dispatch with no tier, because a missing tier takes the session's model.
4. Use the tier of the task (`**Tier:**` in the plan). Reviewers get standard or more; the final review gets capable.
5. When the hub refuses a dispatch because of an overlap of owned paths, wait for the other task to finish. Do not
   split the paths yourself.
6. When the implementer reports, read the status:
   - done: start the review (`drgnx-review`).
   - `done_with_concerns`: read the concerns. If they are about what is correct or about the scope, settle them before
     the review. If they are notes ("this file gets large"), start the review.
   - `needs_context`: give the missing context. Send the task again.
   - blocked: find the cause. A context problem: give more context, same tier. A hard task: send it one tier up. A large
     task: split it with `work op=plan_write`. A wrong plan: record a ruling with `work op=ruling`, then send the task again with
     the ruling.
7. Never send the same task to the same model again with no change. If the implementer says that it is stuck,
   something must change.

Do not fix code yourself as the controller. Your fix gets no review, and it fills your context.

Two implementers run at the same time only on tasks of one wave with no owned path in common. The hub enforces this.
One writing agent for each worktree: give each implementer that runs beside another its own worktree.
Research subagents that only read can run at any time.

## The fix stage

In a fix round, the implementer gets the open critical and important findings of the review.
1. Call `work op=next` with the task's id. Its brief lists the open findings.
2. Fix each critical and important finding. A minor finding stays a note. For a bug, first write a test that shows it,
   and see it fail.
3. Run the check. A fix round needs a new green run at the round's head.
4. Call `work op=impl_report` again.

The hub counts the rounds. Rounds one to three go to the same implementer. Rounds four and five go to a fresh one, one
tier up. After a fix commit, a red run counts as a failed fix. After three failed fixes, the hub asks the user an
architecture question and the task waits.

## The sanctioned exit

When a test or the spec looks wrong, or two of them do not agree, stop. Call `work op=escalate` (a decision for the user) or
`work op=ask` (a question). Then call `work op=task_update` with the status needs-input. Do other work that does not
depend on the answer.

Never make it pass. Do not change, skip or weaken a test to make it green. Do not change the expected value to the value
that the code gives. Do not catch the error and return a default. The hub shows every test edit after red to the
reviewer, and a deleted test or a weaker assertion gets a flag.

A task that waits for an answer did not fail. A task that passes because you changed its test failed.

## What people think, and the rule

| You think | The rule |
|---|---|
| "Too simple to test." | Simple code breaks. The test is short. |
| "I will write the test after." | A test written after passes at once. It proves nothing. |
| "I tested it by hand." | A test by hand has no record and does not run again. Only a run record is evidence. |
| "It passes on my machine." | Only the hub's run record is evidence. |
| "I will skip the red run. I know it fails." | Without the run, the gate red is not met, and the hub refuses `done`. |
| "The test did not compile. That is red." | A compile error is not red, except for a row marked `(red: compile)`. |
| "Deleting hours of work is a waste." | The time is spent. Code that you cannot trust is the waste. |
| "I will keep the old code as a reference." | You will adapt it. That is a test written after. Delete it. |
| "The test is wrong. I will change it." | Stop. Call `work op=escalate`. The reviewer sees every test edit after red. |
| "One small change to the assertion and it passes." | That is reward hacking. Stop and ask. |
| "A subagent can review my work first." | The review is the controller's. A review that you start costs as much and counts for nothing. |
| "This case is different." | It is not. Follow the cycle. |

## Stop at once if

- you wrote code before its test;
- a new test passed the first time;
- you cannot say why a test failed;
- you think "only this once".

Delete the code. Start again from the test.
