---
name: drgnx-debug
description: Use when a task is in its debug stage, or when you meet a bug, a test that fails, a flaky test or behaviour that you do not expect, before you propose a fix
---

# Debug

Find the root cause before you try a fix. A fix of the symptom is a failure.

## The law

No fix before you know the root cause.

If you did not complete phase 1, you cannot propose a fix. This applies most when the bug looks simple, when time is
short, and when a fix already failed.

## What the hub does

- A bugfix starts in its debug stage. It goes to build only when the hub has a red run that shows the bug (the gate
  red).
- The hub counts failed fixes: a fix commit followed by a red run. After the third, it asks the user an architecture
  question, and the task waits. You cannot try a fourth fix before the user answers.
- The hub keeps your hypotheses, your evidence and your dead ends as records. The next agent reads them.

## Phase 1: the root cause

1. **Read the error.** Read each message, warning and stack trace completely. Write down the lines, the paths and the
   codes. The answer is often there.
2. **Make it occur again.** Find the exact steps. Does it occur each time? If not, collect more data. Do not guess.
3. **Look at what changed.** Read the diff and the recent commits, new dependencies, configuration and the environment.
4. **Recall.** Call `memory op=recall` with the symptom and the task's id. Call `tools op=load args={tool: "lane"}` once, then `lane op=flake` if the test can be a flake.
   Read the dead ends of the task: approaches that failed before.
5. **Find the layer.** When the system has several parts (a client, a service, a store), log what goes in and what goes
   out at each boundary. Run once. Find the layer where it breaks. Then look at that layer only.
6. **Trace the bad value back.** Where does it start? What called this with the bad value? Go up until you find the
   source. Fix it at the source.

Use Hrafn's code tools (search, symbols, outline, find usages) to follow the code.

## Phase 2: the pattern

1. Find code in the project that is like the broken code and that works.
2. If you apply a pattern, read the reference completely. Do not skim.
3. List each difference between the code that works and the code that is broken, however small.
4. List what the broken code depends on: other parts, settings, the environment, its assumptions.

## Phase 3: the hypothesis

1. Write one hypothesis: "X is the root cause because Y." Record it with `work op=note` as a finding on the task, with its
   evidence.
2. Make the smallest change that tests the hypothesis. Change one thing at a time.
3. If the hypothesis is false, record that, and write a new one. Do not add a second fix on top of the first.
4. If you do not know, say "I do not understand X". Do not act as if you know.

## Phase 4: the red run, then the fix

1. **Write a test that shows the bug.** Make it the smallest case that fails. Add its name to the task's `**Tests:**`
   step with `work op=task_update`, so that the hub knows the red row.
2. **Run the check** in the task's worktree. The test must fail on an assertion, with the symptom of the bug. The hub
   records the gate red from this run.
3. **Fix the root cause.** Make one change. Do not add "while I am here" changes or a refactor. Use `drgnx-build`.
4. **Run the check again.** The test passes, and the rest of the check is green.

If the fix does not work:
- Stop. Count your fixes.
- Fewer than three: go back to phase 1 with the new data. Record the failed approach with `memory op=dead_end`.
- Three: stop. The hub asks the user an architecture question. Do not try a fourth fix.

## When three fixes fail

This is not a false hypothesis. It is a wrong design. The signs:
- each fix shows a new shared state, a new coupling or a new problem in a different place;
- a fix needs a large refactor;
- each fix makes a new symptom in a different place.

Write what you found for the user with `work op=note`: the three fixes, what each showed, and the design question. Wait for
the answer.

## Flaky tests and timing

Fix a flaky test at its cause: a lost wake-up, a blocking call, a lock held across a wait, an order that the test does
not force. Read the code path. Then force the order in the test. Do not make a timeout longer. Do not add a retry. Do
not run the test many times until it passes.

## When there is no root cause

If the investigation shows that the cause is truly outside (the environment, the timing of an outside service):
1. Record what you looked at.
2. Add the handling that the cause needs: an error message, a check, a log.
3. Tell the user.

Most cases of "no root cause" are an incomplete investigation.

## The sanctioned exit

When the expected behaviour is not clear, or the test and the spec do not agree, stop. Call `work op=ask` for a question,
or `work op=escalate` for a decision. Do not choose the behaviour that makes the test pass.

## Stop and go back to phase 1 if you think

- "A quick fix now, I will look into it later."
- "I will change X and see if it works."
- "I will make several changes, then run the tests."
- "I will skip the test and check it by hand."
- "It is probably X. I will fix that."
- "I do not fully understand it, but this can work."
- "One more fix" (after two failed).

The user's signs that you guess:
- "Is that not happening?": you assumed and did not verify.
- "Will it show us...?": you did not collect evidence.
- "Stop guessing.": you propose fixes before you understand.
- "We are stuck?": your approach does not work.

## What people think, and the rule

| You think | The rule |
|---|---|
| "The bug is simple. I do not need the process." | Simple bugs have root causes too. The process is fast for them. |
| "There is no time for the process." | A systematic search is faster than guesses. |
| "I will try this first, then look into it." | The first fix sets the pattern. Do it correctly from the start. |
| "I will write the test after the fix works." | A fix with no test that failed first does not stay fixed. And the hub has no red. |
| "Several fixes at once save time." | You cannot see which one worked. They cause new bugs. |
| "I see the problem. I will fix it." | To see the symptom is not to know the root cause. |
| "One more fix" (after two failed). | Three failed fixes show a design problem. The hub stops the fourth. |
| "The test is wrong. I will make it agree with the code." | Stop and ask. The expected behaviour is the user's. |
