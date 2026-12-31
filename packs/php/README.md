# drgnx-ext-php: PHP for drgnx

The PHP language extension.

- Parser `php`: [tree-sitter/tree-sitter-php](https://github.com/tree-sitter/tree-sitter-php) (MIT) at commit
  `5b5627faaa290d89eb3d01b9bf47c3bb9e797dea`. drgnx fetches and builds it; this repository holds no copy.
- Parser `html`: the one of the `html` extension; its README names the origin and licence.
- Parser `javascript`: the one of the `javascript` extension; its README names the origin and licence.
- Parser `css`: the one of the `css` extension; its README names the origin and licence.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `test/samples/`: a small sample for the check, written for drgnx.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
