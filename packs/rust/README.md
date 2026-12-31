# drgnx-ext-rust: Rust for drgnx

The Rust language extension.

- Parser `rust`: [tree-sitter/tree-sitter-rust](https://github.com/tree-sitter/tree-sitter-rust) (MIT) at commit
  `18b0515fca567f5a10aee9978c6d2640e878671a`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`), with patterns written for drgnx
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
