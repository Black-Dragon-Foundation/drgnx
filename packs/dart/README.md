# drgnx-ext-dart: Dart for drgnx

The Dart language extension.

- Parser `dart`: [UserNobody14/tree-sitter-dart](https://github.com/UserNobody14/tree-sitter-dart) (MIT) at commit
  `0038280b774b65c1b89ba7fec50624d8baed9fe1`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the query of UserNobody14/tree-sitter-dart (MIT;
  `queries/LICENSE-queries`)
- `queries/tags.scm`: the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later). The span of a function is its signature.
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
