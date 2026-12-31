# drgnx-ext-kotlin: Kotlin for drgnx

The Kotlin language extension.

- Parser `kotlin`: [fwcd/tree-sitter-kotlin](https://github.com/fwcd/tree-sitter-kotlin) (MIT) at commit
  `d6af96d2e23ef0a8ff5ab512864378cf08fba311`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`). That query says that it is
  based on the highlighting of nvim-treesitter (Apache-2.0)
- `queries/tags.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `test/samples/`: a small sample for the check, written for drgnx.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
