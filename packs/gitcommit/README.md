# drgnx-ext-gitcommit: Git commit message for drgnx

Colours and comment signs for Git commit message files.

- Parser: [gbprod/tree-sitter-gitcommit](https://github.com/gbprod/tree-sitter-gitcommit) at commit
  `55a265cf763ec15d6e2d96bb206e3f5e30d82bae`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: A comment sign other than `#` (`core.commentChar`) is not seen (open issues 45, 75).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
