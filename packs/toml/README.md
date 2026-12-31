# drgnx-ext-toml: TOML for drgnx

The TOML language extension.

- Parser `toml`: [tree-sitter-grammars/tree-sitter-toml](https://github.com/tree-sitter-grammars/tree-sitter-toml) (MIT) at commit
  `64b56832c2cffe41758f28e05c756a3a98d16f41`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
