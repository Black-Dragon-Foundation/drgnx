---
name: drgnx-review
description: Use when a task is in its review or final review stage, as the reviewer or as the controller, or when you receive review findings to fix
---

# Review

Three roles use this skill:
- **The controller** starts each review, sends the fix rounds and makes the rulings.
- **The reviewer** reads one task and records its findings. Read `reviewer.md` (the first review of a task, or the
  final review of a branch) or `re-reviewer.md` (the review after a fix round).
- **The implementer** of a fix round receives the findings.

A review is a gate. Do not skip it because the change is small. A review of your own work by yourself does not count.

## What the hub does

- It keeps each finding as a record, with its severity, its place, its verdict and its evidence.
- A critical or important finding sends the task to its fix round. `work op=review_done` is refused while one is open. A minor
  finding stays a note: it starts no fix round, and it stays open for the final review and the user.
- When the task goes into its review, it makes the review package from its own runs: `work op=next` gives it in `package`.
- It counts the rounds. Rounds one to three go to the same implementer. Rounds four and five go to a fresh implementer,
  one tier up. It refuses a dispatch that breaks this.
- It refuses a sixth round. The task waits for the controller's ruling.
- A re-review needs a new green run at the head of the round.
- It flags every test edit made after the red run: a deleted test, a removed or weaker assertion.

## The controller: start a review

1. When the implementer's report is done and the hub accepts it, the task is in review.
2. Give the review to one reviewer that did not write the code. A reviewer of your session that knows this part can do
   it (`drgnx-agents`); if there is none, start one with your harness's subagent tool. Never two for the same task. Give it
   `reviewer.md`, the task's id and the worktree.
   Choose a tier: standard or more. Choose capable for a subtle change (concurrency, state, security).
3. Do not give the reviewer your history. Do not give it the implementer's report: the reviewer reads the hub's records
   and the code.
4. Never tell the reviewer what not to flag. If your prompt says "do not flag", "this is not a defect", "at most minor"
   or "the plan chose this", stop: you judge the findings before the review. Let the reviewer raise them.
5. Do not ask the reviewer to run the tests again. The hub's run records are the evidence.

## The controller: the fix loop

When the review records a critical or important finding, the task goes to its fix round.
1. Call `work op=dispatch` with the task, the implementer's session, the tier and the round that `work op=next` gives. Rounds one to
   three: the same implementer. Rounds four and five: a fresh implementer, one tier up. Tell a fresh one: "An earlier
   implementer tried this task N times. You own it now. Read the task's notes and dead ends."
2. When the implementer reports, send `re-reviewer.md`, the task's id and the round to the reviewer that made the
   findings: it knows them. Start a new one only when you cannot continue that one. A small fix diff then takes a lower
   tier.
3. Repeat until no critical or important finding is open.

Do not fix findings yourself. Your fix gets no review.

A finding that conflicts with the plan's text is yours to rule on. Weigh it against the spec, which is the authority.
Record the ruling with `work op=ruling` before you act. Do not drop the finding because the plan says so.

## The controller: the ruling after round five

After the fifth round, the hub waits for your ruling. For each open finding:
- **The reviewer is wrong, or the point is open to argument:** rule that the code stays, and why.
- **Real, but nothing later builds on it:** rule that it is real and stays open for the final review.
- **Real, and later work builds on it, or it shows a plan defect:** rule on the smallest change that lets the later
  work go on. Carry the ruling into the next task's brief.

Record each with `work op=ruling`: the task, what you decided, why, and what it costs if it is wrong. A ruling with no
reason is refused. Rule only at the cap: a ruling before the cap, to end a loop, is a judgment before the review.

Stop and call `work op=ask` only when the defect makes every path forward a guess.

## The final review

When each task of the plan is done:
1. Start one reviewer on the capable tier with `reviewer.md`, for the whole branch: from the merge base to the head.
   Tell it the rulings and the findings that stayed open, so that it can decide which must be fixed before the merge.
2. If it records findings, send ONE fix round with all of them, to one implementer. Not one implementer for each
   finding.
3. Get exactly one re-review of that fix, from the same reviewer.
4. Rule on what stays open, as after round five. There is no second fix wave.
5. The task goes to finish by itself when each critical or important finding is closed or ruled (`findings_closed`)
   and the hub has a green run at the head of the branch (`branch_green`). Use `drgnx-finish`.

Give the user the list of all your rulings, in order, each with its cost if wrong. A ruling that the user does not see
is a decision made in secret.

## The reviewer

Follow `reviewer.md` or `re-reviewer.md`. In short:
- **Do not trust the report.** The implementer's words are claims. Read the code and the hub's run records.
- Review in two parts: first the spec (missing, extra, misunderstood), then the quality.
- Record each finding with `work op=review_finding`:
  - the task;
  - the severity: critical, important or minor;
  - the place, as file and line;
  - the verdict: confirmed (you showed it), plausible (you think so, with a reason) or rejected (you checked and it is
    not a problem);
  - the evidence: a run, a test, a line;
  - what is wrong.
- When you find nothing more to record, call `work op=review_done`. If no critical or important finding is open, the task goes
  on.

## The implementer: when you receive findings

Read all the findings before you change anything.
1. Say each finding again in your own words. If one is not clear, ask before you fix any of them: the findings can be
   related.
2. Check each one against the code. Is it correct for this code? Does it break something that works? Is there a reason
   for the current code?
3. If a finding is correct, fix it. Then test it.
4. If a finding is wrong, do not fix it. Write the technical reason in your `work op=impl_report` concerns, with the code or the
   test that shows it. The controller rules on it.
5. If a finding is in conflict with a decision of the user, stop and call `work op=ask`.

Fix in this order: what breaks (a crash, security), then the simple fixes, then the complex ones. Test each fix.

Do not answer with praise or thanks ("You are right!", "Great point!"). State the fix, or state the technical reason
against it. If you argued against a finding and you were wrong, say so in one line and fix it.

If a reviewer asks you to "implement it properly", first check that something uses it (find usages). If nothing uses
it, propose to remove it.

## What people think, and the rule

| You think | The rule |
|---|---|
| "Close enough to the spec." | A gap in the spec is not done. Fix it, or rule on it at the cap. |
| "I will fix it myself. A dispatch is overhead." | A fix by the controller gets no review. Send a fix round. |
| "One more round will fix it." | After the cap, rounds do not converge. The hub stops them. Rule. |
| "This finding is wrong. I will drop it." | Rule only at the cap, with `work op=ruling`. A silent drop is forbidden. |
| "The fix was small. Skip the re-review." | A fix with no review is how regressions land. |
| "The implementer says that the tests pass." | Do not trust the report. Read the hub's run records. |
| "The report explains why it is simple on purpose." | A reason in the report is the implementer's opinion of its own work. Judge the code. |
| "The test edit after red is fine." | Read each flagged edit. A weaker assertion that you do not clear is a finding. |
| "The reviewer needs my whole session." | Give it the task and the records. Your history steers it. |
