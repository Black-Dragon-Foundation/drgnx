# drgnx-ext-luau: Luau for drgnx

Colours, folds, definitions and comment signs for `.luau` files.

- Parser: [tree-sitter-grammars/tree-sitter-luau](https://github.com/tree-sitter-grammars/tree-sitter-luau) at commit
  `8c7009de9cec5db2327ec70317104c3048027d2e` (MIT). drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query (MIT, `queries/LICENSE-queries`). The other queries are
  written for drgnx.
- Known limits of the parser: `const` declarations, user-defined type functions, some type packs and the `read` and
  `write` marks of table properties are not parsed (open issues of the parser, read 2026-12-31).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
