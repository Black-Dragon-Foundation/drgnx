---
name: drgnx-next
description: Use when you start a session, after a compaction, after a long wait, or when you do not know what to do next in a project that the drgnx hub tracks
---

# What is next

The hub keeps the state of the work: the tasks, their stages, the gates, the runs, the findings and the rulings. Your
memory of the session is not the state. After a compaction, it is incomplete. The records are complete. Trust the
records over your recollection.

## Start here, every time

1. Call `work op=hello` once per session, if you did not call it. It tells the hub who you are and where you work.
2. Call `work op=next`. With no argument, it answers for the task of your session, else the first task under way.
3. Read the answer (below).
4. Load the skill that the answer names in `skill` and do what it says.
5. Call `work op=inbox` for messages and answers to your questions. Call `work op=ack` for each message when you act on it.

Do this again after each compaction and each long wait. Do not continue from memory.

## The answer of `work op=next`

| Field | What it is |
|---|---|
| task | The id of the task to work on now. |
| stage | Where the task is: brainstorm, spec, plan, debug, build, review, fix, final review, finish or waiting. |
| `gate_waiting` | The gate that the stage needs before it can end. Empty when no gate is missing. |
| `last_run` | The id of the newest run record of the task: the hub's own record of a check. |
| skill | The skill for the stage (the table below). Empty while the task waits. |
| package | In a review: the review package that the hub made from its runs (the head, the runs, the test edits). |
| recap | One line: the task's title, its stage, its round and its kind of work. |
| brief | The task's text, the tasks it depends on, the rulings that touch it, its open findings, and the report contract. |

## The skill for each stage

The hub gives the skill in `skill`. This table shows what each one is for.

| Stage | Skill | Your work |
|---|---|---|
| brainstorm | `drgnx-brainstorm` | Find out what the user wants. Write the spec. |
| spec | `drgnx-brainstorm` | Get the user's approval of the spec. |
| plan | `drgnx-plan` | Write the plan. Get the user's approval. |
| debug | `drgnx-debug` | Find the root cause. Get a red run that shows the bug. |
| build | `drgnx-build` | Red, then green, then the report. |
| fix | `drgnx-build` | One fix round for the open findings. |
| review | `drgnx-review` | Review the task. Record each finding. |
| final review | `drgnx-review` | Review the whole branch. |
| finish | `drgnx-finish` | Make sure the merge is queued. Record what you learned. |
| waiting | none | The task waits for the user or for a ruling. See below. |

Use `drgnx-remember` at any stage when you learn something that the next agent needs.

## The gates

A gate is a fact that only the hub records. It reads the gate from its own run records or from the user's approval.
Your words never meet a gate.

| Gate | What meets it |
|---|---|
| `spec_approved` | The user approves the spec (`ratatoskr task approve ID spec`). |
| `plan_approved` | The user approves the plan (`ratatoskr task approve ID plan`). |
| red | One run in which each red row (a test that the plan names) ran and failed on an assertion. |
| green | A later run, at a later tree, in which the same rows pass and the rest of the check is green. |
| mutations | For each mutation of the plan, a run in which its row failed. |
| review_clean | The reviewer calls `work op=review_done` with no critical or important finding open. |
| `findings_closed` | Each critical or important finding of the task is closed or ruled. |
| `branch_green` | A green run at the head of the branch. |

When `gate_waiting` names a gate, do the work that meets it. Then run the check again. Do not say that the gate is met.
Do not look for a different path round it. When the gate is met, the hub moves the task on from brainstorm, spec, plan,
debug and final review by itself. Call `work op=next` again to see the new stage.

## When the stage is "waiting"

The task waits for one of these:
- an answer to a question (`work op=ask` or `work op=escalate`): call `work op=inbox`; if the answer is not there, do other work
  that does not depend on it;
- a ruling of the controller after the fifth fix round: if you are the controller, use `drgnx-review`;
- an architecture question after three fixes failed: only the user answers it.

A waiting task did not fail. Do not start a new approach to make it move.

## When `work op=next` gives no task

Stop. Tell the user that no task is under way. Do not choose a task yourself. If the user asks you to choose, call
`work op=task_ready` for the ready tasks and propose one.

## When the hub refuses a call

Read the refusal. It names the gate, the rule or the record that is missing. Do what it names, or stop and ask. Do not
try the same call with different words. Do not do the work outside the hub to avoid the rule.

## What the hub does, so you do not

- It keeps the stage. You do not write a progress file or a ledger.
- It records the gates from its runs. You do not report a gate.
- It holds the claims and the leases. Two agents do not get the same task.
- It counts the fix rounds and asks for a ruling after the fifth.
- It asks the user an architecture question after three failed fixes.
- It queues the merge when a task finishes.
