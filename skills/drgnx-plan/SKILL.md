---
name: drgnx-plan
description: Use when a task is in its plan stage and needs a plan with tasks, red rows and owned paths
---

# Plan

1. Read the spec and the code it touches.
2. Write the plan with `plan_write` (its `spec` names the approved spec; a draft spec is refused).
3. Each task of the plan names: its files and the paths it owns, its tests (the red rows, by name), its kind
   (`trivial`, `bugfix`, `feature` or `design`) and its model tier. Two tasks of one wave own no path in common.
4. For a feature, add the mutations table: each mutation, the task and the row that must turn red.
5. The user approves the plan: the hub records the gate `plan_approved`.

Stop and ask with `ask_user` when a task cannot name its red rows. A task with no test is a question, not a plan.
