---
name: drgnx-plan
description: Use when a task is in its plan stage, or when you have an approved spec or clear requirements for work of several steps and no code is written yet
---

# Plan

Write the plan for a builder who knows the language well but does not know this code or this spec. The builder makes a
good choice wherever the plan leaves one open. The builder cannot know what you decided: which files, which names and
signatures, which values from the spec, which tests prove each task. Write those down.

The plan is a record in the hub. The hub reads it: each task's kind, its tier, its owned paths, its red rows and the
mutations. The gates come from these fields, so write them exactly. The hub does not let the work go to build until the
user approves the plan (the gate `plan_approved`).

## Before you write

1. Call `work op=next` for the task and its brief.
2. Call `work op=records` for the spec. The spec is the authority. The plan is its argument. A plan for a design or a
   feature derives from an approved spec; the hub refuses a new plan on a draft spec.
3. Call `memory op=recall` and `work op=decisions` for rules and decisions that touch the work.
4. Call `work op=status` and (after `tools op=load args={tool: "lane"}`) `lane op=read` for other plans and lanes that touch the same files.
5. Read the code with Hrafn's code tools (search, symbols, outline, find usages).

If the spec covers several separate parts, propose one plan for each part. Each plan gives software that works and that
you can test alone.

## The file map

Before the tasks, list each file that the plan makes or changes, and what it is for.
- Give each file one clear purpose and a clear interface.
- Put files that change together in one place. Split by purpose, not by layer.
- In existing code, follow the patterns that are there.
- For each entity with a lifecycle, name its one store, its one writer and its restart story.

## The head of the plan

- **Goal:** one sentence.
- **Architecture:** two or three sentences.
- **Spec:** the spec record that the plan derives from.
- **Global Constraints:** the project-wide requirements of the spec, one line each, with the exact values.
- **Review Focus:** the five inputs or failure modes that the spec implies and that no task's tests exercise, most
  likely first. For each line, add a test to the task that owns the code.

## A task

A task is the smallest unit that has its own test cycle and is worth a fresh reviewer. Put setup, configuration and
docs into the task that needs them. Split only where a reviewer can refuse one task and accept its neighbour.

Each task has these lines. The hub reads the labels, so write them as shown:
- `**Kind:**` one of trivial, bugfix, feature or design. It sets the stages and the gates:

  | Kind | Stages | Gates |
  |---|---|---|
  | trivial | build, finish | green |
  | bugfix | debug, build, review, finish | red, then green; review |
  | feature | plan, build, review, finish | an approved plan; red, green and mutations; review |
  | design | brainstorm, spec, plan, build, review, finish | an approved spec, then as feature |

  Choose the kind that the work is. Only the user makes a kind lighter.
- `**Tier:**` one of mechanical, standard or capable: the model tier of the implementer.
  - mechanical: the task holds the code to write, or it is one file with a complete spec;
  - standard: several files, or integration;
  - capable: design judgment, or wide knowledge of the code.
- `**Depends:**` the tasks that this task waits on. The waves come from these lines.
- `**Files:**` the paths that the task owns. Two tasks of one wave with an owned path in common cannot run at the same
  time; the hub refuses the second dispatch.
- **Interfaces:** what the task consumes from earlier tasks and what it produces for later ones: exact names,
  parameters and return types. The implementer sees only its own task. This block is how it learns the names that its
  neighbours use.
- `- [ ] **Tests:**` a step with one bullet for each red row. The first code span of the bullet is the test's name, as
  the test runner reports it, for example `<test name>`. Add `(red: compile)` only for a row whose red is a compile
  error because the API is new.
- The steps, one action each, with a result that you can check.

## The mutations

Add a table to the plan with the columns m, Task, Mutation and Row. Each row names one realistic change to the product
code (a wrong branch, a missing side effect, a limit that is off by one) and the red row that must fail for it. The hub
meets the gate mutations only when each mutation has a run in which its row failed.

Add a mutation for each change that a red row does not prove: behaviour that changed without a new test, or wiring that
no new test catches when you remove it.

## What a step holds

A step is done when the implementer can write only one reasonable thing from it.
- **A test step:** the test's name and its assertions, with the exact values of the spec.
- **A code step:** the exact signature, the file, and the values that the spec sets. The implementer writes the body.
  Give a body only for an algorithm that the signature and the tests do not set.
- **A check step:** what to run, and the result that shows it passed.
- **A reference to another task:** its Interfaces block. Do not copy its code.

A line that decides nothing ("TBD", "handle edge cases", "add validation") is a gap. A body that the signature and the
tests already set is a transcript. Remove both.

## Write it

Call `work op=plan_write` with the plan, its tasks and their dependencies. Give each task its tier in the field model_tier
(mechanical, standard or capable), and the mutations table in the field mutations (each row: m, task, mutation, row). The gates read these
fields, not the text. A new plan needs its spec, its project and its view path. If the hub refuses the write because
the records changed, call `work op=plan` again and write again on the new version.

## Review it yourself

Read the spec again with fresh eyes. Then:
1. **Coverage:** for each requirement of the spec, find the task that does it. Add a task for each gap.
2. **Steps:** remove each line that decides nothing and each transcript.
3. **Names:** the names and types of later tasks agree with those of earlier tasks.
4. **Gates:** each task of the kind bugfix, feature or design has red rows. Each mutation names a red row.
5. **Review Focus:** each line has its test in a task.
6. **Size:** a plan many times longer than its spec is a transcript of the program. Replace bodies with signatures.

Fix what you find. Do not start a second review.

## The gate

Give the plan to the user. Ask the user to read it and to approve it with `ratatoskr task approve TASK plan` (TASK is
the task's id). Then the hub records the gate `plan_approved` and moves the task on to its build by itself. No agent can
approve: do not record the approval yourself. Call `work op=next`: the next skill is `drgnx-build`.

## When to stop

- The spec has two requirements that cannot both be true: stop and call `work op=escalate`.
- The spec does not answer a question that changes what gets built: stop and call `work op=ask`.
- The spec is not approved: stop. Use `drgnx-brainstorm`.

Do not decide a conflict of the spec yourself. Do not write a plan that hides it.

## What people think, and the rule

| You think | The rule |
|---|---|
| "The kind is feature, but it is small. I will write trivial." | Only the user makes a kind lighter. |
| "The tests are obvious. I will not name them." | Without red rows, the hub has no red to read. The task cannot pass its gate. |
| "I will write the code in the plan. It is faster." | A plan longer than its code is the code. Write signatures and tests. |
| "These two tasks touch one file, but they are small." | The hub refuses two dispatches with an owned path in common. Put a dependency between them. |
| "The user will approve it. I will start the build." | Nothing is built before the gate `plan_approved`. |
