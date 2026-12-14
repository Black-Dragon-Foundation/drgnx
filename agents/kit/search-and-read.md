---
name: drgnx-search-and-read
description: How to find and read code and docs with drgnx's `code` tool (Hrafn) instead of grep, sed or cat. Use before any lookup of a definition, a file's sections, callers, or where something lives.
---

# Search and read with drgnx

drgnx's search (Hrafn) answers what grep, sed and `cat | grep` were used for, faster and in fewer turns. The shell hook
refuses those commands when the `code` tool answers better, and names the call to make instead.

**First:** if your tools are deferred, load the one tool before the first lookup (for Claude Code, ToolSearch
`select:mcp__drgnx__code`). It takes `{op, args}`: `op` names the question, `args` is its arguments. `tools op=help
args={tool: "code", op: "symbols"}` shows an op's arguments.

| You want | Use |
|---|---|
| a file's sections or definitions (a doc's headings too) | `code op=outline args={path}` |
| part of a file | `code op=read args={path, lines: "A-B"}`, `args={symbol}` or `args={handle}` (every hit ends with its handle); a range you were sent and that did not change answers one line, and `fresh: true` asks for the text again |
| a definition | `code op=symbols args={name, match: "exact"}`; several at once: `args={names: ["a","b"]}` |
| where something lives, how it works | `code op=search args={query}` (a question or a name) |
| who calls it | `code op=usages args={name}` |
| an exact string or name in files (an error text, a setting key) | shell grep is fine: `-F`, plain words, `a\|b` |
| part of a file | your Read tool with an offset and a limit |

- `code` serves the project you started in (its docs, notes, plans and code). When you work in a git worktree, pass
  `worktree` (its absolute path) in `args` on every call: the answer is that worktree's, its uncommitted changes
  included.
- Shell grep stays right for one exact string or file name, and for filtering a command's own output (git, a log).
- If `symbols` answers "no definitions" for code that exists, the hub has no grammars for that language yet
  (`ratatoskr packs install`).
