# drgnx-ext-cpp: C++ for drgnx

The C++ language extension.

- Parser `cpp`: [tree-sitter/tree-sitter-cpp](https://github.com/tree-sitter/tree-sitter-cpp) (MIT) at commit
  `f41b4f66a42100be405f96bdc4ebc4a61095d3e8`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the queries of tree-sitter-c and tree-sitter-cpp (MIT;
  `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: written for drgnx (GPL-3.0-or-later)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
