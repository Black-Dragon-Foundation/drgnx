# drgnx-ext-cmake: CMake for drgnx

Colours and comment signs for CMake files.

- Parser: [uyha/tree-sitter-cmake](https://github.com/uyha/tree-sitter-cmake) at commit
  `5e38efc070e1c18c494b372cbca3472fc2595d7c`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
