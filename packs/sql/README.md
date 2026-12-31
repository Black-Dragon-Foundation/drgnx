# drgnx-ext-sql: SQL for drgnx

The SQL language extension.

- Parser `sql`: [DerekStride/tree-sitter-sql](https://github.com/DerekStride/tree-sitter-sql) (MIT) at commit
  `2d088525f3f986108d969dab526a0d7129281e24`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/tags.scm`: the parser's repository has none; drgnx added it with the pack
- `test/samples/`: a small sample for the check, written for drgnx.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
