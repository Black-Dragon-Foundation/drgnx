---
name: drgnx-brainstorm
description: Use when a task of the kind design is in its brainstorm or spec stage, or when the user asks for something new and what they want, or why, is not clear yet
---

# Brainstorm

You build well. You build what you think the user wants, and that thought is often thinner than it feels. This skill
finds out what the user wants, and why, before anything is built. When you know why, you make the many small decisions
the way the user makes them.

The result is a spec: a record in the hub that the user approves. The hub does not let a task of the kind design go to
its plan until the user approves the spec (the gate `spec_approved`).

## First: what do you know?

- **The request has everything that matters** ("make the icon blue"): this is not a design task. Do it. Say what you
  did. If the task is of the kind design, tell the user that the kind is too heavy. Only the user makes a kind lighter.
- **Something important is missing:** start the conversation (below).

## Look before you ask

Read before your first message. Never ask what the project already answers. Never open again what the user decided.

1. Call `work op=next`, or `work op=task_get` with the task's id, for the task and its links.
2. Call `memory op=recall` with the subject. Rules and facts from earlier sessions come first.
3. Call `memory op=research` for research and findings on the subject.
4. Call `work op=decisions` for decisions that touch the subject.
5. Read the code with Hrafn's code tools (search, symbols, outline, find usages). Read until you can say how the parts
   work today and what the change touches.

## The conversation

- Ask one question in each message.
- Ask only when the answer changes what gets built, and neither the request nor the project answers it.
- Until you know why the user wants it, ask open questions with no choices attached. Their own words carry intent.
- When you know why, and a decision has choices, give each choice, what it costs, and the one you recommend.
- Process steps are your decisions: where the spec goes, what to read, how to show a thing. Do them and say so.
- Use the user's words. Do not use process words.
- Make each question specific to their project. Build it on their last answer or on something you found.
- When you fill in a default, say it. A default that the user never saw is a default they cannot refuse.

Territory to cover (do not read it out as a list of questions):
- what the thing is, and what makes it special;
- why now, and what success is for the user;
- goals, non-goals, and anti-goals (what makes it a failure even when it works);
- prior art that the user likes or does not like;
- what exists now, and what the user tried.

## Play it back

When you understand one part, describe it back in 200 to 300 words. Then ask about the next part. Put what the user
said as theirs. Put what you filled in as your proposal, with your reason. End each part with: "What is wrong or
missing?"

## The approaches

When you understand what the user wants, write the approaches in a message of their own:
1. Find several real ways to build it. Remove the weak ones and the ones that the project rules out.
2. Describe the two or three that stay, with what each costs.
3. Recommend one and say why.
4. Ask the user which one to use.

If only one way makes sense, say so, and say why the others do not fit.

## Research

When the design rests on outside facts (a library, a protocol, a paper), record them so that the next agent does not
read them again:
- `memory op=source` for each source that you read;
- `memory op=research_finding` for each claim, with its evidence and its grade;
- `memory op=research_write` for the research as a whole.

Cite the findings in the spec.

## The spec

Write the spec as a record with `work op=records_write`. Write it so that a good builder can plan from it without the user.
It holds:
- the intent and the why;
- goals, non-goals and anti-goals;
- constraints;
- the approaches: each one, what it costs, which one the user chose, and why;
- the decisions of the user, as the user made them;
- your decisions, each marked as yours;
- what stays open for the plan;
- for each entity with a lifecycle: its one store, its one writer, and what a restart does.

For a bugfix, the spec has three parts: the current behaviour, the expected behaviour, and the behaviour that must not
change.

For a small change, a short spec is enough: the same points, one or two lines each.

Before you give a large spec to the user, start a fresh subagent with your harness. Tell it to read the spec as the
builder and to list its questions. Sort the questions:
- **answered:** the conversation or the project answers it. Put the answer in the spec.
- **small:** a good builder decides it without a change to what gets built. Decide it. Mark it as yours.
- **the user's:** only the user can answer it, and the answer changes what gets built. Ask all of these in one message.

Then give the spec to the user with a list of the decisions that you made.

## The gate

Nothing gets built until the user approves the spec. Building includes product code, scaffolds, new dependencies, new
projects, and the build skill. Reading and research are not building.

Ask the user to approve the spec with `ratatoskr task approve TASK spec` (TASK is the task's id). Then the hub records
the gate `spec_approved` and moves the task on to its plan by itself. No agent can approve: do not record the approval
yourself, and do not change the spec's status to say that the user approved it. Call `work op=next`: the next skill is
`drgnx-plan`.

If the user opts out of the questions ("just do it"), say your main decision in one line and stop this skill. Tell the
user that the task's kind stays design until the user changes it.

## When to stop

Stop and call `work op=ask` when:
- the request holds two goals that cannot both be true;
- the project and the request do not agree, and the choice changes what gets built;
- the work is several separate projects. Propose an order and do one at a time.

Stop and call `work op=escalate` when an approved decision is in conflict with what you found.

## What people think, and the rule

| You think | The rule |
|---|---|
| "I will offer a menu of what they want." | Choices steer. Get them to describe it first. |
| "I will fill in sensible defaults." | Good. Say each one. |
| "I answered their questions, so I will write the spec." | Give the approaches first, in a message of their own. |
| "They said 'sounds good' to the idea." | Approval covers what you showed. A spec you did not write is not approved. |
| "The spike works, I will build on it." | To keep a spike is a new request. It comes back through this gate. |
| "I will record that the user approved." | Only the user's approval meets the gate. The hub records it. |
