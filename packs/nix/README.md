# drgnx-ext-nix: Nix for drgnx

Colours and comment signs for Nix files.

- Parser: [nix-community/tree-sitter-nix](https://github.com/nix-community/tree-sitter-nix) at commit
  `a122db16a4d7886c838f5ecc2183d38e35fdb921`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: The parser is slow on some large files (open issue 142). The pipe operator is not parsed (open issue 83).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
