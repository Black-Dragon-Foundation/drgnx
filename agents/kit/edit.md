---
name: drgnx-edit
description: How to change files: drgnx's `change` tool for one place or many, your own Edit and Write only for a file it does not serve, never a sed, perl or python script. Use before any change to a file.
---

# Editing files

## One place: one call

A small change of a text that you know needs no read: `change op=edit args={path, old, new}`. `old` must stand once
in the whole file and has at most 40 lines; else the answer names the lines where it stands. For all else, read with
`code op=read`, then `change op=edit args={at: "PATH@A-B PROOF", old, new}`: the keys of one change are the args,
with no list. Both are checked and written to the disk in this one call (`commit: false` keeps the change in your
overlay). `at` is the path with the last line of the read; `code op=read args={symbol: "NAME"}` gives a definition's
text and that line at once.

## Several places or files: one `change` call

Collect the edits that belong together and send them in one call, also over several files.

With `changes` (and with `patch`, `replace` and the other ops) a change goes into your overlay, not to the disk.
`tx op=check args={paths: [...]}` shows the parse errors and other problems (it runs no compiler) and gives a token;
`tx op=commit args={token}` writes the files that the check saw. `tx op=discard args={paths: [...]}` drops them.
`commit: true` on a `change` call does the three in one: it writes only what that call changed.

All agents of one session (you and your subagents) share one overlay. Name only your own files in `paths`, at
`check` and at `discard`: a call of yours with no `paths` is refused while the overlay holds a file, and the refusal
names the files. `paths` separates files, not agents: a file that another agent changed too carries its change, so
leave it and wait or ask. `check` and `discard` name the files that they cover.

| You want | Use |
|---|---|
| a small change of a text that you know | `change op=edit args={path, old, new}`: `old` once in the file, at most 40 lines |
| edit lines that `code op=read` showed | `change op=edit args={changes: [{at: "PATH@A-B PROOF", from, to, new}]}`: `at` is the path with the last line of the read; `from` and `to` are the first and last line of the place, whole and with their spaces; also `{at, old, new}` (a part of a line), `{at, after: "line", new}`, `{at, lines: "A-B", new}` and `{at, new}` (all of it). `edits: [...]` makes several places of one `at` |
| new lines at a place with no read | `{path, after: 0, new}` at the start, or `{path, create: true, new}` |
| one replacement in a list of places | `change op=replace args={handles, old, new, word}` or `{handles, pattern, rewrite}`; a place is a handle, `path:line@hash` from a search, `path:all` or `crates/**/*.rs:all`; the answer counts each file, `show: true` lists the changed lines |
| rename a Rust definition and its uses | `change op=rename args={def: "path:line@hash", to}` |
| add, remove or move parameters, with every call | `change op=signature args={def, edits: [{add: {at, decl, value}}, {remove: {at}}, {move: {from, to}}]}` |
| move an item to another file, with its imports and users | `change op=move args={def, to}` |
| add, remove or prune `use` lines | `change op=imports args={add, remove, prune}` |

- `rename`, `signature` and `move` change only what they prove. For each other use the call refuses and lists it: put it
  in `include` or `skip`. A line "not proven" in an answer is yours to check.
- A call is made whole or not at all: when one change is refused, nothing of the call is written.
- The answer shows what changed: do not read the files again to see it.
- A place needs its proof (or `path:line@hash`): `path:line` and `path` with `lines` are refused, because another
  agent of your session can have read the file after you. The refusal gives the handle and the text to call again with.
- A text of a place must stand exactly once in the range: else the call is refused with the lines where it stands.
  Give more lines of it (two lines may name a place). `from` alone with a whole new body under the first line of a
  body is refused: give `to`.
- The answer of an `edit` gives the proof of each new range (`PATH@A-B PROOF`), for the next change there; `(was
  C-D)` behind it says which lines were replaced, when their count is another one: look at it, it is how a forgotten
  `from` shows.

## When you use your own edit tool

- When the edit hook refuses Edit or Write for a file, make the `change` call that the refusal names.
- In a git worktree, pass `worktree` (its folder name or absolute path) in `args` of `change` and `tx`, as for `code`.
- Never write a `sed -i`, `perl -pi` or `python3` script to change one file or a few, and never a heredoc into a
  project file: the shell hook refuses them.
- **One exception:** a codemod for one mechanical change across many files, where Edit would take dozens of calls.
  Keep the script out of the repository, run it once, read the resulting diff, fix any odd hunk with Edit, and name the
  codemod in the commit message.
- Never a compile-driven fixer (a script that patches each compiler error): type errors are fixed by hand.
