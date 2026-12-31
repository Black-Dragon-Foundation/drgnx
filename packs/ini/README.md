# drgnx-ext-ini: INI for drgnx

Colours and comment signs for INI files.

- Parser: [justinmk/tree-sitter-ini](https://github.com/justinmk/tree-sitter-ini) at commit
  `e4018b5176132b4f3c5d6e61cea383f42288d0f5`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: A line that ends with a backslash (systemd) and a comment after a value are not parsed as such (open issues 13, 19).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
