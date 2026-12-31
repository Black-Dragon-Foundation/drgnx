# drgnx-ext-python: Python for drgnx

The Python language extension.

- Parser `python`: [tree-sitter/tree-sitter-python](https://github.com/tree-sitter/tree-sitter-python) (MIT) at commit
  `bffb65a8cfe4e46290331dfef0dbf0ef3679de11`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
