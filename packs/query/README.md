# drgnx-ext-query: Tree-sitter query for drgnx

Colours and comment signs for Tree-sitter query files.

- Parser: [tree-sitter-grammars/tree-sitter-query](https://github.com/tree-sitter-grammars/tree-sitter-query) at commit
  `c92c0dc9a685373e0e74cd81efc38dd19dd85199`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: `.scm` is also the ending of Scheme files; they get these colours.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
