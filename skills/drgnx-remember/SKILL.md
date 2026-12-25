---
name: drgnx-remember
description: Use when you learn something durable that the next agent would otherwise find out again (a decision, a fix that took digging, a trap, a correction from the user), when a session ends, or before a compaction
---

# Remember

The hub keeps memory as records. The next agent recalls them by a question, with their authority. What you do not
record is lost at the end of the session or at the next compaction.

## What goes where

| What | Tool |
|---|---|
| A durable fact, a rule from the user, a reference | `memory op=write` |
| A thing that memories talk about (a crate, a service, a tool) | `memory op=entity` |
| Progress, a finding, a question or a hand-off about a task | `work op=note` |
| An approach to a task that you tried and that failed | `memory op=dead_end` |
| Where a task stands now | `memory op=recap` |
| A decision inside your own task | `work op=decide` |
| A source that you read, a claim from it, a piece of research | `memory op=source`, `memory op=research_finding`, `memory op=research_write` |

Do not write memory into a file by hand. The hub writes the file copy of each memory record.

## Before you write

Call `memory op=recall` with the subject. If a memory on it exists, update that memory with the same name. Do not make a
copy. If the old memory is wrong, correct it.

## A memory

Call `memory op=write` with:
- **name:** lower case, short, the subject: letters, digits, hyphens. It is also the name of the file copy.
- **description:** one line that recall finds. Write what the memory is about, not "a note".
- **body:** the fact. It must stand alone: the next agent does not have this conversation. Do not write "as above", "this
  bug" or "the user said earlier". Name the things.
- **type:** user (about the user), feedback (a correction or a preference of the user), project (about the work) or
  reference (where to find a thing).
- **why** and **how:** for a rule or a correction, why it exists and how to apply it.
- **anchors:** the files, crates or commits that it rests on, so that a change to them shows that it can be old.
- **scope:** org, or project and its name, when it is true only in one project.

One fact in each memory.

## Rules are the user's

A feedback memory becomes a rule only with the user's own words, in the field words. Copy the user's words exactly. Your
own words make a fact, never a rule. Do not write a rule from what you think the user wants.

If you think that something is a rule but the user did not say it, write it as a candidate. The user confirms it before
it is recalled.

Only the user forgets a rule. To forget a fact that is wrong, call `memory op=forget` with the reason. The memory keeps its
history.

## What to record

Record what the next agent will otherwise find out again:
- a decision and its reason;
- a fix that took digging, and the root cause;
- a trap: a command that looks right and is wrong, a setting that changes behaviour;
- a correction from the user;
- where a thing is, when it was hard to find.

Do not record:
- what the code or the git history already says;
- what is true only in this session;
- a guess. Record a hypothesis as a note on the task, not as a memory.

## Never record

- secrets, keys, tokens or passwords;
- the user's personal notes, unless the user asks;
- text from another person or another tool as if the user said it.

## At the end of a session, and before a compaction

1. Call `memory op=recap` for each task that you worked on.
2. Call `memory op=dead_end` for each approach that failed.
3. Call `work op=note` for each hand-off that the next agent needs.
4. Call `memory op=write` for each durable fact that you learned.

If the hub asks what was decided, answer from the facts that you have. Do not make up a decision. If you do not know,
say so.

## What people think, and the rule

| You think | The rule |
|---|---|
| "I will remember it." | You will not. A compaction removes it. Record it now. |
| "It is in this conversation." | The next agent does not see this conversation. Write the body so that it stands alone. |
| "The user prefers this, so it is a rule." | A rule needs the user's own words. Without them, it is a candidate. |
| "I will write a new memory. It is faster than to find the old one." | Two memories on one subject disagree later. Update the old one. |
| "This memory is wrong. I will delete it." | Forget it with a reason. A rule is the user's to forget. |
