# drgnx-ext-haskell: Haskell for drgnx

The Haskell language extension.

- Parser `haskell`: [tree-sitter/tree-sitter-haskell](https://github.com/tree-sitter/tree-sitter-haskell) (MIT) at commit
  `97288e585b0bd44199720280d067fa35bacd81ff`. drgnx fetches and builds it; this repository holds no copy. An older
  commit writes past its memory ("corrupted size vs. prev_size", upstream issue 158): do not go back to one.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `test/samples/`: a small sample for the check, written for drgnx.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
