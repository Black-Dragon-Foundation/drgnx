# drgnx-ext-terraform: Terraform for drgnx

The Terraform language extension.

- Parser `terraform`: [tree-sitter-grammars/tree-sitter-hcl](https://github.com/tree-sitter-grammars/tree-sitter-hcl) (Apache-2.0) at commit
  `ab500d33245a48ddd76a95e75877c26711d31120`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from nvim-treesitter/nvim-treesitter (Apache-2.0;
  `queries/LICENSE-queries`)
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
