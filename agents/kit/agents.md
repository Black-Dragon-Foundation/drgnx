---
name: drgnx-agents
description: When to start another agent, when to give the work to one that already knows it, when to retire one, and how to use reviewers. Use before you start a subagent or a reviewer.
---

# Work with other agents

A new agent reads the rules, the design and the code again before its first useful step. An agent that wrote or read a
part knows it already. So the first question is never "which agent do I start?" but "who knows this part?".

## Do it yourself

A lookup, one edit or a check of a few calls needs no agent. The brief and the report cost more than the work.

## Reuse first

Before a start, look at the agents of your session, the finished ones too. Most harnesses can send a message to a
finished agent, and it goes on with all that it knows. Send the work to the agent that wrote or read the part:
- a repair of its own work;
- the next step in the same files;
- a second look at a design or a change that it reviewed.

If your harness cannot continue an agent, the records do it: the task, its notes and its dead ends (`work op=task_get`).

## Start a new one only when

- nobody in the session knows the part;
- the agent that knows it is busy, and the work cannot wait;
- its context is nearly full;
- the work is a judgement, and the agent that knows the part wrote it;
- the parts are independent, and it saves time to do them at the same time.

A limit on the number of agents is a maximum, not a number to fill.

## The brief

An agent knows only what you write to it. Name:
- the goal, and the task in the hub;
- the files, and the worktree;
- what is decided, and what to leave alone;
- the one check that proves the work;
- the form of the report.

Limit the scope in words. Point to a file or a record; do not paste it. To an agent that you continue, write only what is
new.

## Retire an agent when

- its part is joined, and no next step in its files is planned;
- its context is nearly full;
- it repeats an error, or asks for what it already knew;
- three repairs of the same fault failed: then a new agent looks with fresh eyes, from the records and not from the old
  agent's opinion.

First it writes what the next one needs as a note on its task (`work op=note`): what is done, what is open, what failed.
An agent that waits for its own check is not finished. Do not retire it, and do not start a second one for its work.

## Reviewers

- A reviewer did not write what it reviews. This is the only reason to prefer an agent that does not know the part.
- One reviewer looks at the whole change when all its parts are together. Do not start one for each part, unless the hub
  asks for a review of the task.
- Name the risks in their order, the worst first: lost data, private data, then wrong behaviour. Do not name what to
  leave out.
- The second look, after the repairs, goes to the same reviewer. It checks its findings and the repair, not all again.
- A small repair needs no reviewer. A test shows it.
- Before a start, say what the reviewer can find that a test, or you, cannot. If you have no answer, do not start it.

## While they work

- One writer for each file. Two agents that write at the same time have different files, or each its own worktree.
- Do not do the work that you gave away.
- A report is a claim. Look at the run and at the change before you tell the user that it works.
