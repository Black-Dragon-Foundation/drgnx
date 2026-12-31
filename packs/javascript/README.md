# drgnx-ext-javascript: JavaScript for drgnx

The JavaScript language extension.

- Parser `javascript`: [tree-sitter/tree-sitter-javascript](https://github.com/tree-sitter/tree-sitter-javascript) (MIT) at commit
  `108b2d4d17a04356a340aea809e4dd5b801eb40d`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `helpers/debug-fork-shim.js`: for the debugger, carries the messages of the debug adapter of a fork in the sandbox.
  Written for drgnx (GPL-3.0-or-later).
- `helpers/debug-node-preload.js`: for the debugger, gives each child process its own debug port. Written for drgnx
  (GPL-3.0-or-later).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
