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
| a file's sections or definitions (a doc's headings too) | `code op=outline args={path}`; fields and variants are counted (`members: true`), `within: "NAME"` opens one definition |
| part of a file | `code op=read args={path: "src/x.rs:1-20"}`; several at once: `args={paths: ["a.rs:1-20", "b.rs"]}`; also `args={symbol}` or `args={handle}`; a large range answers folded (`full: true` for every line) |
| a definition's text, to read or to change it | `code op=read args={symbol: "NAME"}`: one call, and its last line is the proof for an edit |
| where names are defined | `code op=symbols args={name, match: "exact"}`; several at once: `args={names: ["a","b"]}` |
| where something lives, how it works | `code op=search args={query}` (a question or a name) |
| who calls it | `code op=usages args={name}` |
| an exact string or name in code (an error text, a setting key) | `code op=search args={text: "…"}` lists every exact match with its line; `code op=usages args={name}` for a name |
| several words, or only which files or how many (`grep -l`, `-c`) | `code op=search args={any: ["a","b"], answer: "files"}` (or `"count"`), with `path` to keep to one place |

**Fewer, fuller calls.** Each call sends your whole context again. Before you call, collect what you need to know: several
places in one `read` (`paths`), several names in one `symbols` (`names`), several words in one `search` (`any`). Read the
range that `outline` or `symbols` gives, not the whole file. Do not read again what an answer already showed.

- A `search` with no `scope` answers the code first, then up to 3 documents marked `[docs]`; `scope: code` or
  `scope: docs` answers one kind alone.
- `code` serves the project you started in (its docs, notes, plans and code). When you work in a git worktree, pass
  `worktree` (its absolute path) in `args` on every call: the answer is that worktree's, its uncommitted changes
  included.
- The hook judges your native Grep tool as it judges the shell's grep, and your Glob tool is always allowed (it lists
  names). A content search over code is refused with the call to make, and so is a file list or a count that `code` asks the same way.
- Grep stays right for docs, kb and plans (one exact string), for a file Hrafn does not hold (a git-ignored local file,
  a secret, a binary: before it refuses, the hook asks Hrafn, and a file Hrafn "does not hold" is allowed), for `-L`,
  `-v` and a `-l` or `-c` with a flag, path or pattern that `code` has no form for, and for filtering a command's own output (git, a log). `code op=why args={path}`
  says why a file is or is not in the index.
- Your own Read tool is for a file that Hrafn does not hold (a log, a picture, a git-ignored file). For a file that it
  holds, the hook refuses Read and names the `code op=read` call with the same lines.
- When an answer is wrong or empty for a thing that exists, say so to the user or in a note, with the exact call. Do not
  only go round it.
- If `symbols` answers "no definitions" for code that exists, the hub has no grammars for that language yet
  (`drgnx packs install`).
