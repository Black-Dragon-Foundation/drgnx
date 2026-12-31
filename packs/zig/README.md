# drgnx-ext-zig: Zig for drgnx

The Zig language extension.

- Parser `zig`: [tree-sitter-grammars/tree-sitter-zig](https://github.com/tree-sitter-grammars/tree-sitter-zig) (MIT) at commit
  `6479aa13f32f701c383083d8b28360ebd682fb7d`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/tags.scm`: the parser's repository has none; drgnx added it with the pack
- `test/samples/`: a small sample for the check, written for drgnx.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
