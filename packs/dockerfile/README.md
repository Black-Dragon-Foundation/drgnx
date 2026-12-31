# drgnx-ext-dockerfile: Dockerfile for drgnx

The Dockerfile language extension.

- Parser `containerfile`: [wharflab/tree-sitter-containerfile](https://github.com/wharflab/tree-sitter-containerfile) (MIT) at commit
  `1df9124b22a72dde8683aab6f762ff4857acfeab`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
