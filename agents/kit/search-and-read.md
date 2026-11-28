---
name: drgnx-search-and-read
description: How to find and read code and docs with drgnx's search tools (Hrafn) instead of grep, sed or cat. Use before any lookup of a definition, a file's sections, callers, or where something lives.
---

# Search and read with drgnx

drgnx's search (Hrafn) answers what grep, sed and `cat | grep` were used for, faster and in fewer turns. The shell hook
refuses those commands when one of these tools answers better, and names the call to make instead.

**First:** if your tools are deferred, load them before the first lookup (for Claude Code, ToolSearch
`select:mcp__drgnx-code__search,mcp__drgnx-code__symbols,mcp__drgnx-code__outline,mcp__drgnx-code__find_usages,mcp__drgnx-search__search,mcp__drgnx-search__outline`).

| You want | Use |
|---|---|
| a file's sections or definitions (a doc's headings too) | `outline` |
| a definition | `symbols` (`name=X match=exact`); several at once: `names=["a","b"]` or `name="^(a\|b)$" match=regex` |
| where something lives, how it works | `search` (a question or a name) |
| who calls it | `find_usages` |
| an exact string or name in files (an error text, a setting key) | shell grep is fine: `-F`, plain words, `a\|b` |
| part of a file | your Read tool with an offset and a limit |

- `drgnx-search` serves the folder you started in (its docs, notes and plans); `drgnx-code` serves a repository inside
  it. When you work in a git worktree, pass `worktree` (its absolute path) on every `drgnx-code` call: the answer is
  that worktree's, its uncommitted changes included.
- Shell grep stays right for one exact string or file name, and for filtering a command's own output (git, a log).
- If `symbols` answers "no definitions" for code that exists, the hub has no grammars for that language yet
  (`ratatoskr packs install`).
