# drgnx-ext-make: Make for drgnx

Colours and comment signs for Make files.

- Parser: [tree-sitter-grammars/tree-sitter-make](https://github.com/tree-sitter-grammars/tree-sitter-make) at commit
  `b96175ccd8f5419a1b781db4551b19bce7540f5a`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: `private override`, `$(@:.a=.b)` and parentheses in quotes give error nodes (open issues 20, 23, 24).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
