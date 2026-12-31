# Third-party sources

Files derived from another project's code carry an `Adapted-from: <source>` line in their header. `<source>` is the
`##` heading of an entry below. Both directions hold: every `Adapted-from` names an entry, and every entry is named by
at least one file.

Format of an entry, one `##` section per source:

    ## <name or URL used in the Adapted-from line>

    - URL: where the code lives
    - Commit: the revision the code was taken from
    - Licence: the SPDX identifier of the licence it was taken under
    - Files: the files in this tree derived from it

The licence texts of these sources are in `LICENSES/third-party/`.

Entries:

## https://github.com/zed-industries/zed@347f171a3fd00a3b672382d78348b37bd969d17c crates/gpui_linux/src/linux/wayland/serial.rs

- URL: https://github.com/zed-industries/zed
- Commit: 347f171a3fd00a3b672382d78348b37bd969d17c (2026-10-24)
- Licence: Apache-2.0 (`LICENSES/third-party/LICENSE-APACHE`); the adapted file is `GPL-3.0-or-later AND Apache-2.0`
- Files: `crates/ui/skel/src/wayland/serial.rs` (the input serial tracker, copied with small changes noted in its
  header)

## https://github.com/zed-industries/zed@347f171a3fd00a3b672382d78348b37bd969d17c crates/gpui_linux/src/linux/wayland/clipboard.rs

- URL: https://github.com/zed-industries/zed
- Commit: 347f171a3fd00a3b672382d78348b37bd969d17c (2026-10-24)
- Licence: Apache-2.0 (`LICENSES/third-party/LICENSE-APACHE`); the adapted file is `GPL-3.0-or-later AND Apache-2.0`
- Files: `crates/ui/skel/src/wayland/clipboard.rs` (the offers' MIME tracking, reading a `receive` pipe and writing a
  `send` descriptor; the calloop parts rewritten for the reader thread, the changes noted in its header)
## https://codeberg.org/dnkl/foot@cb2771788998f6a6288e2de8273c55a8214551e0 ime.c

- URL: https://codeberg.org/dnkl/foot
- Commit: cb2771788998f6a6288e2de8273c55a8214551e0 (2026-09-18)
- Licence: MIT (`LICENSES/third-party/LICENSE-MIT-foot`); the adapted file is `GPL-3.0-or-later AND MIT`
- Files: `crates/ui/skel/src/wayland/text_input.rs` (foot's text-input-v3 logic: pending state applied on `done`, the
  commit-serial check, enable on enter and disable on leave; rewritten in Rust)

## https://github.com/zed-industries/zed@347f171a3fd00a3b672382d78348b37bd969d17c crates/gpui_linux/src/linux/wayland/cursor.rs

- URL: https://github.com/zed-industries/zed
- Commit: 347f171a3fd00a3b672382d78348b37bd969d17c (2026-10-24)
- Licence: Apache-2.0 (`LICENSES/third-party/LICENSE-APACHE`); the adapted file is `GPL-3.0-or-later AND Apache-2.0`
- Files: `crates/ui/skel/src/wayland/cursor_theme.rs` (loading an Xcursor theme through `wayland-cursor` and showing
  one cursor image on a pointer surface; sizes, names and the reload rules are the project's own, carried over from its retired earlier Nidhogg shell and noted in the file's header)

Crates locked for the cursor theme (`Cargo.lock`; fetched from crates.io, vendored unmodified in the release's vendor tarball; MIT, accepted by `deny.toml`): `wayland-cursor` 0.31.14 and `xcursor` 0.3.11, from crates.io.

## https://github.com/WebKit/WebKit@029da7d3d074a75a24c2413e98b183a8bbfcfb62 Source/WebCore/platform/graphics/UnitBezier.h

- URL: https://github.com/WebKit/WebKit
- Commit: 029da7d3d074a75a24c2413e98b183a8bbfcfb62 (2026-08-28, the last commit that touched the file)
- Licence: BSD-2-Clause (`LICENSES/third-party/LICENSE-BSD2-webkit`); the adapted file is `GPL-3.0-or-later AND BSD-2-Clause`
- Files: `crates/ui/glitnir/src/ease.rs` (the cubic-Bézier solver for CSS easing curves: sample table, Newton steps,
  bisection; rewritten in Rust)

## https://lucide.dev lucide-static@1.69.0 icons

- URL: https://github.com/lucide-icons/lucide (the icons as lucide-static 1.69.0 ships them, the set drgnx carries in
  `etc/icons`)
- Commit: the lucide-static 1.69.0 release
- Licence: ISC (`LICENSES/third-party/LICENSE-ISC-lucide`); the icons Lucide took from Feather also MIT
  (`LICENSES/third-party/LICENSE-MIT-feather`); the adapted file is `GPL-3.0-or-later AND ISC AND MIT`
- Files: `crates/ui/glitnir/src/icon/lucide.rs` (each icon's SVG shapes as Rust data, drawn by `glitnir::icon`)

## https://github.com/josephg/editing-traces concurrent/friendsforever.json.gz and concurrent/clownschool.json.gz

- URL: https://github.com/josephg/editing-traces (the `concurrent` folder, master)
- Author: Joseph Gentle
- Licence: CC BY 4.0 (https://creativecommons.org/licenses/by/4.0/), as the repository's README states for each of
  these two sets; the files are unchanged data
- Files: `crates/hub/spor/tests/traces/friendsforever.json.gz` and `crates/hub/spor/tests/traces/clownschool.json.gz`
  (test data for the merge engine of `spor`, with `SOURCE.md` beside them as the attribution; not built into any binary)

Crates locked for SVG on macOS (the shell's feature `svg`; `Cargo.lock`;
fetched from crates.io, vendored unmodified in the release's vendor tarball; each under a licence `deny.toml` accepts,
which `cargo deny` checks): `resvg` 0.45.1 and `usvg` 0.45.1, with `arrayref` 0.3.9, `arrayvec`
0.7.8, `autocfg` 1.5.1, `base64` 0.22.1, `bitflags` 1.3.2, `bytemuck` 1.25.2, `core_maths` 0.1.1, `data-url` 0.3.2,
`euclid` 0.22.14, `float-cmp` 0.9.0, `fontconfig-parser` 0.5.8, `fontdb` 0.23.0, `imagesize` 0.13.0, `kurbo` 0.11.3,
`libm` 0.2.16, `memmap2` 0.9.12, `num-traits` 0.2.19, `pico-args` 0.5.0, `png` 0.17.16, `rgb` 0.8.53, `roxmltree`
0.20.0, `rustybuzz` 0.20.1, `simplecss` 0.2.2, `siphasher` 1.0.4, `slotmap` 1.1.1, `strict-num` 0.1.1, `svgtypes`
0.15.3, `tiny-skia` 0.11.4, `tiny-skia-path` 0.11.4, `tinyvec` 1.13.3, `ttf-parser` 0.25.1, `unicode-bidi` 0.3.18,
`unicode-bidi-mirroring` 0.4.0, `unicode-ccc` 0.4.0, `unicode-properties` 0.1.5, `unicode-script` 0.5.9, `unicode-vo`
0.1.0, `version_check` 0.9.5 and `xmlwriter` 0.1.0.

Crate locked for the line model's MARK sections (`crates/core/hlidskjalf`, carried by the glitnir crate into the
shell's builds; `Cargo.lock`; fetched from crates.io, vendored unmodified in the release's vendor
tarball; MIT OR Apache-2.0, accepted by `deny.toml`): `regex-lite` 0.1.6, no default features but `std` and `string`.

## The highlight queries of the built-in packs (`packs/*/queries/highlights.scm`)

- URL: the grammar repositories below, each file taken from its `queries/highlights.scm` at the commit that the pack's
  grammar is pinned to (so a query meets the grammar it was written for). Kotlin's file (of its parser repository,
  MIT) says that it is based on the highlighting of nvim-treesitter (Apache-2.0); both are named.
- Licence: MIT, but Apache-2.0 for tree-sitter-elixir, nvim-treesitter, tree-sitter-query, tree-sitter-ini,
  tree-sitter-just and tree-sitter-wit. Each pack keeps
  the licence text of its source as `queries/LICENSE-queries`.
- Changes: only the patterns inside the portable predicate subset are kept (`#eq?`, `#match?` with a portable regexp,
  `#any-of?`, `#not-eq?`, `#not-match?`: `skald::highlights::check`); a header comment of each file counts the patterns
  left out. C++ is the C queries and then the C++ ones; JavaScript and then TypeScript make the TypeScript and TSX
  files, as the TypeScript repository's `tree-sitter.json` lists them. No other change.
- Files and commits:
  - c: tree-sitter/tree-sitter-c@3aa2995549d5d8b26928e8d3fa2770fd4327414e
  - cpp: tree-sitter-c (as above) and tree-sitter/tree-sitter-cpp@f41b4f66a42100be405f96bdc4ebc4a61095d3e8
  - csharp: tree-sitter/tree-sitter-c-sharp@362a8a41b265056592a0c3771664a21d23a71392
  - css: tree-sitter/tree-sitter-css@6a442a3cf461b0ce275339e5afa178693484c927
  - dart: UserNobody14/tree-sitter-dart@0038280b774b65c1b89ba7fec50624d8baed9fe1 (also `queries/tags.scm`)
  - dockerfile: wharflab/tree-sitter-containerfile@1df9124b22a72dde8683aab6f762ff4857acfeab (MIT, with the notice of
    tree-sitter-dockerfile, which it builds on); property names have the colour of a type
  - markdown: tree-sitter-grammars/tree-sitter-markdown@a17750cc77a990ed1995a148dc1fc32acc6929eb (`highlights.scm` of
    the block grammar and, as `highlights-inline.scm`, of the inline one; MIT; the upstream files say they come from
    nvim-treesitter); the capture names are changed to names that have a colour
  - elixir: elixir-lang/tree-sitter-elixir@02a6f7fd4be28dd94ee4dd2ca19cb777053ea74e
  - go: tree-sitter/tree-sitter-go@12fe553fdaaa7449f764bc876fd777704d4fb752
  - haskell: tree-sitter/tree-sitter-haskell@c30d812bc90827f1a54106a25bc9a6307f5cdcec
  - html: tree-sitter/tree-sitter-html@d9219ada6e1a2c8f0ab0304a8bd9ca4285ae0468
  - java: tree-sitter/tree-sitter-java@94703d5a6bed02b98e438d7cad1136c01a60ba2c
  - javascript: tree-sitter/tree-sitter-javascript@108b2d4d17a04356a340aea809e4dd5b801eb40d
  - json: tree-sitter/tree-sitter-json@4d770d31f732d50d3ec373865822fbe659e47c75
  - kotlin: fwcd/tree-sitter-kotlin@d6af96d2e23ef0a8ff5ab512864378cf08fba311, which says it is based on
    nvim-treesitter/nvim-treesitter
  - sql: DerekStride/tree-sitter-sql@2d088525f3f986108d969dab526a0d7129281e24
  - swift: alex-pinkus/tree-sitter-swift@82bb3a533e0801fd2bbaa11dc49676e10bf41948
  - zig: tree-sitter-grammars/tree-sitter-zig@6479aa13f32f701c383083d8b28360ebd682fb7d
  - lua: tree-sitter-grammars/tree-sitter-lua@db16e76558122e834ee214c8dc755b4a3edc82a9
  - luau: tree-sitter-grammars/tree-sitter-luau@8c7009de9cec5db2327ec70317104c3048027d2e
  - php: tree-sitter/tree-sitter-php@5b5627faaa290d89eb3d01b9bf47c3bb9e797dea
  - python: tree-sitter/tree-sitter-python@bffb65a8cfe4e46290331dfef0dbf0ef3679de11
  - ruby: tree-sitter/tree-sitter-ruby@71bd32fb7607035768799732addba884a37a6210
  - rust: tree-sitter/tree-sitter-rust@18b0515fca567f5a10aee9978c6d2640e878671a
  - shell: tree-sitter/tree-sitter-bash@487734f87fd87118028a65a4599352fa99c9cde8
  - terraform: nvim-treesitter/nvim-treesitter@5cd21b87616e532f40c0dea11ec35b42e3301d17 (`runtime/queries/hcl/`; the
    pack pins no grammar, and the HCL repository has no queries)
  - cmake: uyha/tree-sitter-cmake@5e38efc070e1c18c494b372cbca3472fc2595d7c
  - csv and tsv: tree-sitter-grammars/tree-sitter-csv@8a3fa76c436c7774b65318ab3471678637169398
  - diff: tree-sitter-grammars/tree-sitter-diff@3f1a49f4033c037654cae6c5826d0d4a447f53cc
  - dotenv: pnx/tree-sitter-dotenv@a8c8c604a4a63f670199bd55c09cebb4b3f5a9b3
  - gitattributes: tree-sitter-grammars/tree-sitter-gitattributes@7f48311d6b1a83c1a1f5a0c16f7b36e13002ca30
  - gitcommit: gbprod/tree-sitter-gitcommit@55a265cf763ec15d6e2d96bb206e3f5e30d82bae
  - gitconfig: the-mikedavis/tree-sitter-git-config@3a61756a81a86291a0f48e3eeeaa0692b9981aa9
  - gitrebase: the-mikedavis/tree-sitter-git-rebase@32686d6b72980b36f876ae2d07719c9c3ed154e2
  - graphql: written for drgnx (joowani/tree-sitter-graphql has no query)
  - ini: justinmk/tree-sitter-ini@e4018b5176132b4f3c5d6e61cea383f42288d0f5
  - just: casey/tree-sitter-just@5685543a6e64f66335e25518c9ae8ffa1dae3d01
  - make: tree-sitter-grammars/tree-sitter-make@b96175ccd8f5419a1b781db4551b19bce7540f5a
  - nix: nix-community/tree-sitter-nix@a122db16a4d7886c838f5ecc2183d38e35fdb921
  - proto: coder3101/tree-sitter-proto@68a898a1715f1b0fce0d21ae6d1f4e24c60fcb2c
  - query: tree-sitter-grammars/tree-sitter-query@c92c0dc9a685373e0e74cd81efc38dd19dd85199
  - scss: simeonoff/tree-sitter-scss@db0072fc9af1a2b488b646b4e6360e96541f495d
  - wit: bytecodealliance/tree-sitter-wit@da195e4e3a670187abdddee948a115dbe30ebc21
  - xml: tree-sitter-grammars/tree-sitter-xml@e1c7ecca3858f3b014a5ac010eb297dea3d931f7
  - toml: tree-sitter-grammars/tree-sitter-toml@64b56832c2cffe41758f28e05c756a3a98d16f41
  - tsx and typescript: tree-sitter-javascript (as above) and
    tree-sitter/tree-sitter-typescript@8e13e1db35b941fc57f2bd2dd4628180448c17d5
  - yaml: tree-sitter-grammars/tree-sitter-yaml@b733d3f5f5005890f324333dd57e1f0badec5c87

## https://github.com/likec4/likec4@v1.62.0

- URL: https://github.com/likec4/likec4
- Commit: the release v1.62.0 (npm `likec4` 1.62.0)
- Licence: MIT; the libraries and the font inside the page are MIT and OFL-1.1 (`LICENSES/third-party/LICENSE-likec4-page`)
- Files: `docs/architecture/map.html` (the interactive architecture map: LikeC4's page with the model
  `docs/architecture/drgnx.c4`)
