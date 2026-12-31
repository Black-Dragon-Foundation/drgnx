# drgnx-ext-typescript: TypeScript for drgnx

The TypeScript language extension.

- Parser `typescript`: [tree-sitter/tree-sitter-typescript](https://github.com/tree-sitter/tree-sitter-typescript) (MIT) at commit
  `8e13e1db35b941fc57f2bd2dd4628180448c17d5`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the queries of tree-sitter-javascript and tree-sitter-typescript
  (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`), with patterns written for drgnx
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
