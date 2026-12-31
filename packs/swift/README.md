# drgnx-ext-swift: Swift for drgnx

The Swift language extension.

- Parser `swift`: [alex-pinkus/tree-sitter-swift](https://github.com/alex-pinkus/tree-sitter-swift) (MIT) at commit
  `82bb3a533e0801fd2bbaa11dc49676e10bf41948`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `test/samples/`: a small sample for the check, written for drgnx.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
