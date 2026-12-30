---
name: drgnx-knowledge
description: Search the project's notes and docs before answering "how or why do we…" or starting unfamiliar work, and write down what the next agent would otherwise rediscover. Use at the start of unfamiliar work and after learning something durable.
---

# Knowledge: search first, capture what you learned

- **Before** answering "how or why do we…", or starting work in an unfamiliar area, ask `code op=search`
  (the project's docs, notes and plans) and `memory op=recall` (what earlier sessions learned, and the user's rules)
  with the question. The answer may already be written down.
- **After** you learn something the next agent would otherwise rediscover (a decision, a fix that took digging, a
  gotcha), save it with `memory op=write`, one fact per memory, and update an existing one instead of adding a second.
  What a person must read goes into the project's docs.
- **Progress, plans and findings of a task** go into the hub (`work op=note`, `work op=plan_write`), never into a plan,
  ledger or progress file of your own.
- If a note and the code disagree, the code wins: fix the note in the same change.
