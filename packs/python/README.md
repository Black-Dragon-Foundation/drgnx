# drgnx-ext-python: Python for drgnx

The Python language extension.

- Parser `python`: [tree-sitter/tree-sitter-python](https://github.com/tree-sitter/tree-sitter-python) (MIT) at commit
  `bffb65a8cfe4e46290331dfef0dbf0ef3679de11`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `helpers/debug-fork-shim.py`: for the debugger, carries the messages of the debug adapter of a fork in the sandbox.
  Written for drgnx (GPL-3.0-or-later).
- `helpers/debug-hot-reload.py`: for the debugger, puts the changed functions of a saved file into the stopped
  program. Written for drgnx (GPL-3.0-or-later); the idea follows the tool jurigged, and no text of it is here.
- `helpers/debug-origin.py`: for the debugger, records where the watched values are stored during a replay. Written
  for drgnx (GPL-3.0-or-later).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
