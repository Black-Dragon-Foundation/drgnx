---
name: drgnx-track
description: Keep tasks, plans, designs, research and what you learn as records in the hub, with the exact call for each. Use when you start or end a piece of work, plan, design, read sources, or want to write a plan, ledger or progress file.
---

# Track the work in the hub

The hub's records are the state of the work. They stay after a compaction, the next agent finds them, and the user sees
them. A plan, ledger or progress file of your own goes stale, and nobody finds it: do not write one, also when a brief
asks for it.

The tools are `work` and `memory`, each with `op` and `args`. If your tools are deferred, load both with the first call.
`tools op=help args={tool: "work", op: "note"}` shows the arguments of one op: ask it before the first use of an op
that is not below.

## When, and which call

| When | Call |
|---|---|
| you start work on a subject | `memory op=recall args={query}`, `work op=task_find args={query}`, `memory op=research args={query}` |
| you start a task | `work op=task_get args={id: "task:bl-…", include: ["notes", "links"]}`, then `work op=task_claim args={id}`: keep the `lease` of the answer |
| there is no task for the work, or you find a fault that you do not repair now | `work op=task_create args={title, body, acceptance, labels}` |
| one task must wait for another | `work op=task_link args={src, kind: "blocks", dst}`: `src` is the one that must end first |
| a step is done | `work op=note args={about: "task:bl-…", text}`: the commit, what is done, what is open |
| you found something out | the same with `kind: "finding"` and `sources` |
| you ran a check | `work op=report_test args={command, passed, failed, summary}` |
| you changed files outside the `change` tool | `work op=report_edit args={paths, summary}` |
| an approach failed | `memory op=dead_end args={task, text}` |
| the task is complete | `work op=task_complete args={id, lease, note}`; the user closes it |
| you stop before the end, or a long piece ends | `memory op=recap args={task, objective, verified, changes, remaining}` |
| you learned a lasting fact, or the user corrected you | `memory op=write` (`drgnx-remember`) |

## Plans and designs

- A plan of several tasks: `work op=plan_write` (`drgnx-plan`). A few loose tasks need no plan: create and link them.
  A task that exists already is a step with its id: `tasks: [{number, id}]`. Never write it a second time.
- A design or a decision that the user must approve: `work op=records_write args={kind: "spec", base_version: 0, project,
  path, title, sections: [{heading, body}]}`. To change it, read it with `work op=records args={record}` and give back its
  version as `base_version`, and the `key` of each section that you replace.
- Only the user approves. Write what the user decided as a note on the record, with the user's words in
  `sources: [{said: "…"}]` and `kind: "finding"`.

## Research

First `memory op=research args={query}`: perhaps somebody read it already. Then:
- **The short way, for one piece of research:** `memory op=research_write args={title, question, body, sources}`. The body
  has numbered claims with `[S1]`; each line of `sources` is `locator (how it was read)`.
- **One claim at a time:** `memory op=source args={locator, read_how}` gives an id; `memory op=research_finding
  args={claim, grade, evidence: [{source: ID}]}` takes it.
- A claim must stand alone. Write down also what you looked for and did not find.

## The words that the hub takes

Most refused calls had one of these wrong:
- an id is whole: `task:bl-…`, never `bl-…`;
- the key is `id` in the `task_` ops, `task` in `memory op=recap` and `memory op=dead_end`, `about` in a note, `record` in
  `work op=records`; `task_find` takes `query`; `report_test` and `report_edit` take no task;
- `read_how`: `first-hand`, `extracted` or `snippet`;
- `grade`: `first-hand`, `secondhand`, `vendor`, `self-reported` or `our-inference`;
- `scope` of a memory or a research: `org` or `project:NAME`;
- `for_records` and `for_ids` name a spec, a decision or a memory; only `for_ids` takes a task too;
- `include`: `links`, `notes` or `history`; `kind` of a note: `progress`, `finding`, `question` or `handoff`;
- `sources` go only on a note with `kind: "finding"`: `{path, lines}`, `{url}` or `{said}`;
- a task that another one blocks cannot be claimed, and `blocked` is not a status that you set: link the blocker.

## Agents that you start

Name the task's id in the brief, and tell the agent to write its notes there. Then its result stays when the agent is
gone, and you can read it with one `work op=task_get`.
