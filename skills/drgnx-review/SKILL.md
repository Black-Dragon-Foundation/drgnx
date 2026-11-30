---
name: drgnx-review
description: Use when a task is in review or final review and you are the reviewer or the controller
---

# Review

Read `reviewer.md` (a first review) or `re-reviewer.md` (a later round). The reviewer is given the hub's review package:
the task's text, the hub's own run records, the test edits made after red and the commits. It is not given the
implementer's report. Do not trust the report: read the records and the code.

For each problem, call `review_finding_add` with its severity, `file:line`, verdict (`confirmed`, `plausible` or
`rejected`), the evidence and what is wrong. A review with a finding goes to a fix round: call `dispatch` with the
round and a model tier. Rounds one to three go to the same implementer. Rounds four and five go to a fresh one, one
tier up. A sixth round needs your ruling: record it with `ruling_add`.

When the review finds nothing more, call `review_done`. It is refused while a finding is open.
