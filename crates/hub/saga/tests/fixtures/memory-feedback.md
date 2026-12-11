---
name: merge-after-green
description: "Fast-forward main to the release branch after every green full check, without asking: the local check is the gate"
metadata:
  node_type: memory
  type: feedback
  originSessionId: 00000000-0000-4000-8000-000000000001
  modified: 2026-11-23T14:02:48.826Z
---

The user, on a Monday: "we should also start merging things into main".

**Why:** finished work was piling up on the release branch.

**How to apply:**
- After every green full check, push the release branch and fast-forward main, without asking.
- Never force.

Related: [[no-ci-yet]], [[batched-merge-checks]].
