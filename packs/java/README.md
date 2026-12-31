# drgnx-ext-java: Java for drgnx

The Java language extension.

- Parser `java`: [tree-sitter/tree-sitter-java](https://github.com/tree-sitter/tree-sitter-java) (MIT) at commit
  `94703d5a6bed02b98e438d7cad1136c01a60ba2c`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
