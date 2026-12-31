# drgnx-ext-elisp: Emacs Lisp for drgnx

The Emacs Lisp language extension.

- Parser `elisp`: [Wilfred/tree-sitter-elisp](https://github.com/Wilfred/tree-sitter-elisp) (MIT) at commit
  `0cbf0906d9ee707c8c109422fba9cdd17ae13dcf`. drgnx fetches and builds it; this repository holds no copy.
- `queries/chunks.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/folds.scm`: written for drgnx (GPL-3.0-or-later)
- `queries/tags.scm`: adapted from the tags query of Wilfred/tree-sitter-elisp (MIT;
  `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
