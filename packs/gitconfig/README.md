# drgnx-ext-gitconfig: Git config for drgnx

Colours and comment signs for Git config files.

- Parser: [the-mikedavis/tree-sitter-git-config](https://github.com/the-mikedavis/tree-sitter-git-config) at commit
  `3a61756a81a86291a0f48e3eeeaa0692b9981aa9`. drgnx fetches and builds it; this repository holds no copy.
- `queries/highlights.scm` is adapted from the parser's query; its licence is in
  `queries/LICENSE-queries`.
- Known limits: A repository's `.git/config` is not taken: `config` is the name of many other files.
- Licence of the other files: GPL-3.0-or-later (`LICENSE`).

Check the folder with `drgnx packs check .`.
