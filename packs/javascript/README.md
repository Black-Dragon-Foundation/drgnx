# drgnx-ext-javascript: JavaScript for drgnx

The JavaScript language extension.

- Parser `javascript`: [tree-sitter/tree-sitter-javascript](https://github.com/tree-sitter/tree-sitter-javascript) (MIT) at commit
  `108b2d4d17a04356a340aea809e4dd5b801eb40d`. drgnx fetches and builds it; this repository holds no copy.
- Parser `jsdoc`: [tree-sitter/tree-sitter-jsdoc](https://github.com/tree-sitter/tree-sitter-jsdoc) (MIT) at commit
  `b253abf68a73217b7a52c0ec254f4b6a7bb86665`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
