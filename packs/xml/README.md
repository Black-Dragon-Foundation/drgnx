# drgnx-ext-xml: XML and SVG for drgnx

Colours and comment signs for XML and SVG files.

- Parser: [tree-sitter-grammars/tree-sitter-xml](https://github.com/tree-sitter-grammars/tree-sitter-xml) at commit
  `e1c7ecca3858f3b014a5ac010eb297dea3d931f7`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: A processing instruction with data before the root element on one line, and non-ASCII attribute names, are not parsed (open issues 40, 41).
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
