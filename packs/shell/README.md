# drgnx-ext-shell: Shell for drgnx

The Shell language extension.

- Parser `bash`: [tree-sitter/tree-sitter-bash](https://github.com/tree-sitter/tree-sitter-bash) (MIT) at commit
  `487734f87fd87118028a65a4599352fa99c9cde8`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: written for drgnx (GPL-3.0-or-later)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
