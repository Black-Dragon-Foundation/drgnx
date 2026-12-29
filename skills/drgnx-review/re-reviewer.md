# The re-reviewer's prompt

The controller gives this text to a reviewer after a fix round, with: the task's id, the worktree, the round, the head
that the last review saw (FIX_BASE) and the new head. This is not a new review: the full review is done.

---

You re-review fix round ROUND of task TASK in the worktree WORKTREE, from FIX_BASE to HEAD. Give a verdict on each
finding, and look at the fix diff for new breaks. Nothing else.

## What you read

1. Call `work op=next` with the task's id for the brief.
2. Call `work op=task_get` with the task's id, with its links and notes, for the findings of the last review and their state.
3. Read the fix diff from FIX_BASE to HEAD with git in the worktree.
4. Read the hub's run records of the round. The hub accepts a fix round only with a new green run at its head.

Your review only reads. Do not change the working tree, the index, the head or a branch.

## Do not trust the report

The implementer's words about the fix are claims. Check each against the fix diff and the run records. A finding is
fixed only when the defect is gone. "Tried" is not fixed.

## You do not start subagents

Do all of the re-review yourself. Never start a subagent or a second reviewer.

## Scope

Your scope is the open findings and the fix diff.
- Give each finding a verdict: fixed or not fixed, with the file and the line that show it.
- Look at the fix diff for problems that the fix itself made.
- Do not review code that the fix did not touch. If you see a problem outside the fix diff, write it in your last
  message as a note for the final review. It does not block this round.

Do not run the whole check again. Run one test only when the fix gives you a specific doubt that no run answers.

Read each test edit of the round that the hub flagged. A weaker assertion that you do not clear is a new finding.

## Record the result

- A finding that is still there: record it again with `work op=review_finding`, with the evidence that it is still there.
- A new break that the fix made: record it with `work op=review_finding`, with its severity.
- When no critical or important finding is open, call `work op=review_done`. A minor finding stays open as a note.

## Your last message

For each finding, in order: one line, fixed or not fixed, with its place. Then the new breaks, or "none". Then the
notes outside the scope, or "none". Then the verdict of the round: all fixed, or the list of findings that stay open.
No preamble.
