---
name: drgnx-edit
description: How to change files: drgnx's `change` tool for many places, your Read, Edit and Write tools for one, never a sed, perl or python script. Use before any change to a file.
---

# Editing files

## Several places or files: one `change` call

A change goes into your overlay, not to the disk. `tx op=check` shows the parse errors and other problems (it runs no
compiler) and gives a token; `tx op=commit args={token}` writes the files that the check saw. `tx op=discard` drops them.

All agents of one session (you and your subagents) share one overlay. Pass `args={paths: [...]}` with your own files
to `tx op=check` and `tx op=discard`: then your commit writes only those files, and you drop only their text. `paths`
separates files, not agents: a file that another agent changed too carries its change. `check` and `discard` name the
files that they cover.

| You want | Use |
|---|---|
| edit lines that `code` showed | `change op=edit args={changes: [{handle, lines: "A-B", new}]}`; `lines` is a part of the handle's range in the file's line numbers, and `{handle, new}` replaces it all. A `read` ends with its handle; `search`, `symbols`, `outline` and `usages` give handles with `handles: true` |
| new lines at a place | `{handle, after: N, new}` (N a line of the handle's range), `{path, after: 0, new}` at the start, or `{path, create: true, new}` |
| one replacement in a list of places | `change op=replace args={handles, old, new, word}` or `{handles, pattern, rewrite}`; a place is a handle, `path:line@hash` from a search, `path:all` or `crates/**/*.rs:all` |
| rename a Rust definition and its uses | `change op=rename args={def: "path:line@hash", to}` |
| add, remove or move parameters, with every call | `change op=signature args={def, edits: [{add: {at, decl, value}}, {remove: {at}}, {move: {from, to}}]}` |
| move an item to another file, with its imports and users | `change op=move args={def, to}` |
| add, remove or prune `use` lines | `change op=imports args={add, remove, prune}` |

- `rename`, `signature` and `move` change only what they prove. For each other use the call refuses and lists it: put it
  in `include` or `skip`. A line "not proven" in an answer is yours to check.
- A call is made whole or not at all: when one change is refused, nothing of the call is written.
- The answer shows what changed: do not read the files again to see it.
- A place needs its handle (or `path:line@hash`): `path:line` and `path` with `lines` are refused, because another
  agent of your session can have read the file after you. The refusal gives the handle and the text to call again with.
- The answer of an `edit` gives a handle for the range you held: use it for the next change there.

## One place

- Change a file with Read, then Edit (the exact old and new text), or Write for a new file. When the edit hook refuses
  it, make the `change` call that the refusal names, then `tx op=check` and `tx op=commit`.
- In a git worktree, pass `worktree` (its absolute path) in `args` of `change` and `tx`, as for `code`.
- Never write a `sed -i`, `perl -pi` or `python3` script to change one file or a few, and never a heredoc into a
  project file: the shell hook refuses them.
- **One exception:** a codemod for one mechanical change across many files, where Edit would take dozens of calls.
  Keep the script out of the repository, run it once, read the resulting diff, fix any odd hunk with Edit, and name the
  codemod in the commit message.
- Never a compile-driven fixer (a script that patches each compiler error): type errors are fixed by hand.
