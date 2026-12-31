# drgnx-ext-just: Just for drgnx

Colours and comment signs for Just files.

- Parser: [casey/tree-sitter-just](https://github.com/casey/tree-sitter-just) at commit
  `5685543a6e64f66335e25518c9ae8ffa1dae3d01`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: Some nested quotes, `\#` and `{{` in a backtick command are not parsed (open issues 159, 169, 215).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
