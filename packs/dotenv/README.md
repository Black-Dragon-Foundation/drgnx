# drgnx-ext-dotenv: Environment file for drgnx

Colours and comment signs for Environment file files.

- Parser: [pnx/tree-sitter-dotenv](https://github.com/pnx/tree-sitter-dotenv) at commit
  `a8c8c604a4a63f670199bd55c09cebb4b3f5a9b3`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: The extension adds colours only. It does not change which files drgnx treats as private.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
