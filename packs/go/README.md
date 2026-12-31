# drgnx-ext-go: Go for drgnx

The Go language extension.

- Parser `go`: [tree-sitter/tree-sitter-go](https://github.com/tree-sitter/tree-sitter-go) (MIT) at commit
  `12fe553fdaaa7449f764bc876fd777704d4fb752`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
