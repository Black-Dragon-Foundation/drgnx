# drgnx-ext-c: C for drgnx

The C language extension.

- Parser `c`: [tree-sitter/tree-sitter-c](https://github.com/tree-sitter/tree-sitter-c) (MIT) at commit
  `3aa2995549d5d8b26928e8d3fa2770fd4327414e`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: written for drgnx (GPL-3.0-or-later)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
