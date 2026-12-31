# drgnx-ext-elixir: Elixir for drgnx

The Elixir language extension.

- Parser `elixir`: [elixir-lang/tree-sitter-elixir](https://github.com/elixir-lang/tree-sitter-elixir) (Apache-2.0) at commit
  `02a6f7fd4be28dd94ee4dd2ca19cb777053ea74e`. drgnx fetches and builds it; this repository holds no copy.
- Parser `heex`: [phoenixframework/tree-sitter-heex](https://github.com/phoenixframework/tree-sitter-heex) (MIT) at commit
  `f6b83f305a755cd49cf5f6a66b2b789be93dc7b9`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm`: adapted from the parser's query (Apache-2.0; `queries/LICENSE-queries`)
- `test/samples/`: a small sample for the check, written for drgnx.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
