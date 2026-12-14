---
name: drgnx-finish
description: Use when a task is in its finish stage, or when the work of a branch is complete, its review is clean, and you must decide how the work lands
---

# Finish

The hub queues the merge. You do not merge, push or tag on your own. This skill makes sure that the work is ready to land,
that the merge is queued, and that the next agent knows what you learned.

## What the hub does

- A task goes to finish only when each critical or important finding is closed or ruled (`findings_closed`) and the
  hub has a green run at the head of the branch (`branch_green`); it moves there by itself when the run is recorded.
  A minor finding stays open as a note: name it to the user. A trivial task goes to finish after its green run.
- When a task goes to finish, the hub queues the merge of its branch, if the task's record names the repository, the
  branch, the head and a target (a release line or main).
- The merge queue lands the work in order and refuses an entry with no green run at its head.

## Steps

1. **Check the state.** Call `work op=next` with the task's id. The stage is finish, and no gate is missing. If a gate is
   missing, go back to the skill of the stage. Do not say that the gate is met.
2. **Check the head.** The green run must be at the head that lands. If you made a commit after the last green run, run
   the full check again in the worktree. A green run proves only the tree that it ran on.
3. **Check the queue.** Call `tools op=load args={tool: "queue"}` once, then `queue op=read`. Find the entry for the branch: its target, its head and what it waits for.
   - If there is no entry, the task's record does not name the branch or the target. Call `work op=note` on the task with
     the repository, the branch, the head and the target that you expect, and tell the user. Do not merge by hand.
   - If the entry is refused, read the reason. Fix the cause in the worktree, or tell the user.
4. **Confirm the target.** The target is the branch that the work started from, as the plan or the task says. If you
   are not sure, ask the user. A merge into the wrong branch costs much to undo.
5. **Write the recap.** Call `memory op=recap` for the task: the objective, what you verified, the changes, the dead ends
   and what remains.
6. **Record what you learned.** Use `drgnx-remember` for each durable fact, decision or trap.
7. **List the rulings.** If you were the controller, give the user every ruling that you made, in order, each with its
   cost if wrong.
8. **Tell the user.** Say what lands, where, and what stays open.

## The user decides

Some decisions are only the user's:
- a push to a shared branch, or a pull request;
- a merge outside the queue;
- a change to the target;
- to throw the work away.

Present the choice and wait.

To throw the work away, the user must ask for it in clear words. Then list what is lost (the branch, its commits, the
worktree) and ask the user to type "discard". Only that word is a confirmation.

## The worktree

The worktree stays until the work lands. Fixes after a review are made there.

When the work landed:
- Remove only a worktree that this work made.
- Never remove a worktree that another agent or plan uses.
- If git refuses to remove it because of changes or files that are not committed, these files exist only there. Never
  force the removal. Show the user the files and ask: commit them, move them, or delete them.

## When to stop

- The check at the head is red: stop. Do not land. Read the failure. Use `drgnx-debug`.
- The queue refuses the merge: stop. Read the reason. Do not merge by hand.
- A push is refused because the remote moved: stop. Do not force the push. Tell the user.

## What people think, and the rule

| You think | The rule |
|---|---|
| "The tests passed earlier in the session." | Run the check on the tree that lands. A green run proves only its own tree. |
| "They want it merged. I will merge it." | The queue lands it. A merge outside the queue is the user's decision. |
| "The target is obviously main." | Confirm the branch that the work started from, or ask. |
| "The failure after the merge is a flake." | A red result stops the landing. Look into it. |
| "The work is done, so the worktree is clutter." | It stays until the work lands. |
| "This other worktree looks old. I will remove it." | Remove only what this work made. |
| "Git refused the removal. I will force it." | The refusal means the files exist only there. Ask the user. |
| "The push was refused. A force push fixes it." | The remote moved. Look into it. Force only when the user asks. |
| "'Yes, get rid of it' is a confirmation." | Only the typed word "discard" is. |
