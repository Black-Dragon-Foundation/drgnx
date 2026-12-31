# drgnx-ext-php: PHP for drgnx

The PHP language extension.

- Parser `php`: [tree-sitter/tree-sitter-php](https://github.com/tree-sitter/tree-sitter-php) (MIT) at commit
  `5b5627faaa290d89eb3d01b9bf47c3bb9e797dea`. drgnx fetches and builds it; this repository holds no copy.
- Parser `phpdoc`: [claytonrcarter/tree-sitter-phpdoc](https://github.com/claytonrcarter/tree-sitter-phpdoc) (MIT) at commit
  `03bb10330704b0b371b044e937d5cc7cd40b4999`. drgnx fetches and builds it; this repository holds no copy.
- Parser `html`: the one of the `html` extension; its README names the origin and licence.
- Parser `javascript`: the one of the `javascript` extension; its README names the origin and licence.
- Parser `jsdoc`: the one of the `javascript` extension; its README names the origin and licence.
- Parser `css`: the one of the `css` extension; its README names the origin and licence.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
