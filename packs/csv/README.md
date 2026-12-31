# drgnx-ext-csv: CSV for drgnx

Colours for CSV files.

- Parser: [tree-sitter-grammars/tree-sitter-csv](https://github.com/tree-sitter-grammars/tree-sitter-csv) at commit
  `8a3fa76c436c7774b65318ab3471678637169398`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: A file whose fields are divided by `;` is not divided into fields (open issue 9).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
