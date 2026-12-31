# drgnx-ext-markdown: Markdown for drgnx

The Markdown language extension.

- Parser `markdown`: [tree-sitter-grammars/tree-sitter-markdown](https://github.com/tree-sitter-grammars/tree-sitter-markdown) (MIT) at commit
  `a17750cc77a990ed1995a148dc1fc32acc6929eb`. drgnx fetches and builds it; this repository holds no copy.
- Parser `markdown-inline`: [tree-sitter-grammars/tree-sitter-markdown](https://github.com/tree-sitter-grammars/tree-sitter-markdown) (MIT) at commit
  `a17750cc77a990ed1995a148dc1fc32acc6929eb`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- `queries/highlights-inline.scm`: adapted from the parser's query (MIT; `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
