# vordr: the orchestration gates' pure core

`vordr` holds what the hub decides without touching a machine: the pack's policy paths (`pack`), job rows and failure
classes, and the job pack (`jobs`).

## The job pack (`jobs`)

`.drgnx/jobs.toml` is a project's jobs as data (`jobs::FILE`; format version `jobs = 1`). `jobs::load(text, file)`
reads it with `toml_edit`, so every refusal carries its file and line (`LintError`); `lint` returns them all.

- **Tables**: `[toolchains.NAME]`, `[caches.NAME]`, `[[artifact]]`, `[[stage]]`, `[pipelines]`, `[gate]`, `[defaults]`.
  Defaults merge under each entry; `JobPack::resolve(name)` inlines the toolchain and caches into one `forseti::Canon`,
  the input of the artifact key.
- **Names, never guesses**: a parser or dialect not in the lists is refused by name (`PARSERS` equals the executor's; a
  hub test keeps them equal). `timebox`, `stall` and `silent` need a `why`. `host-mise` is refused. A toolchain image
  needs `@sha256:` and 64 hex digits, or `{artifact = "NAME"}`.
- **Placeholders** are validated; `{key:NAME}` is allowed only in `env`.
- **Reserved**: matrix, sync, sparse, shards, bisect, `kind = "fetch"`, `parser = "ktap"`, `os = "macos"`,
  `expect.log-has`, git-URL inputs, `{cell.*}`, `{shard}` and `{input.*}` are refused with "not built yet (after
  launch)", so a pack never silently ignores them.
- **Overlay**: `merge_overlay(repo, overlay)` adds the overlay's entries and replaces entries of the same name (listed in
  `replaced`). The hub finds the pack in `ratatoskr::runners::jobpack`: an author's run reads the frozen tree, a gate the
  base commit; then the overlay (the project setting `jobs-overlay`, a folder with its own `jobs.toml`). A job that
  comes from the overlay places only on `mine` runners, and the overlay's files are never mirrored.

## Presets (`preset`, `units`)

`preset::parse(text, file, name)` reads one preset file with the same `file:line` refusals; `preset::builtin(name)`
reads the embedded ones (`presets/*.toml`, listed in `presets/builtin.rs`). `JobPack::resolved(stage)` (`preset/resolved.rs`)
is the one place where a preset meets a stage. It picks the project's preset by name first (`JobPack::presets`, set by the
caller that read `.drgnx/presets/`), then the built-in one, and gives a `ResolvedStage`: what the job runs with, and the
stage's entry with the preset inlined, so `JobPack::resolve` gives a key that sees a preset change. The stage's own value
wins, and a table (`env`, a cache's `env`) merges variable by variable. A stage with `split = "units"` and no `units` of its
own gets the preset's table as its `units` (`split_units`, which refuses a split stage that lists none). A stage with no
`preset` keeps its key.

A new field of a preset cannot be read and then ignored: `resolved`, `canon` (the key) and the hub's `plan_stage` take the
structs apart by patterns with no `..`, so a field that nobody uses does not compile. A field that is not in the key is named
in `canon`, with why. `every_key_of_a_preset_reaches_the_job` has one row for each key of the reader's lists: a changed value
changes the job, is refused, or the row says where the key is used. A key with no row fails it.

A word that a pack may no longer have is first a note (`JobPack::notes`, `Cx::note`): accepted, with its line, in the hub's
log and in `jobs pack lint` and `jobs pack show`. A hub reads the packs of older branches and of a gate's base commit, so a
refusal comes one release later.

An error in one stage does not refuse the whole pack when the rest can be read. The reader calls `Cx::refuse` instead of
`Cx::err`, and `JobPack::refusals` (a preset's: `Preset::refusals`) holds the error with whose it is: an entry, a toolchain or a
cache. `jobs pack lint` lists them all. The plan of a check asks `JobPack::refused` for each stage and artifact that it uses
(`jobpack::usable`) and is refused before anything runs. The placeholders go this way.

The one `[units]` reader is `lines` (`NAME DIR DEP…`, in `units/`): a tool whose own listing is another shape gets a
`command` in its preset that prints it (the Rust preset pipes `cargo metadata` through `jq`, the Node ones run a
script). The old `cargo-metadata` and `npm-workspaces` readers are refused with that advice. A standards test
(`tests/agnostic.rs`) keeps the runner crates free of tool names.

### Adding a preset

1. Add `presets/NAME.toml` (copy the closest one; every key is listed in `preset.rs`) and one line in
   `presets/builtin.rs`. `tools` names only what every stage of the preset needs (`java`, not `gradle`: a project may have a
   wrapper script). A cache whose variables make a build need a program has that program as its `tool`. A tool's count goes in
   `jobs-env` when the tool has a variable for it: a flag is right only for a tool whose every command takes it.
2. `every_builtin_preset_lints_clean` covers the file; add a fixture project under `test/fixtures/projects/` when the
   language is a launch target.
3. A tool whose unit listing is not `NAME DIR DEP…` needs a reader in `units/` (a pure function over text) and a
   `Reader` variant; prefer making the tool print `lines`.

Tests: `the_hello_c_pack_parses`, `each_reserved_field_says_not_built_yet`, `a_limit_without_a_reason_is_refused`,
`the_allowed_keys_are_in_the_fields_list` and the rest of `jobs::tests`.

- **Caches** (`[caches.NAME]`): `kind`, `env`, `sharing` (`shared` or `locked`) and `budget-gib` are parsed into
  `CacheDef` and written in the entry's canonical form, so `runners::check` resolves a stage's caches
  (`forseti::caches::CacheSpec`) from the pack alone. drgnx's own pack is `.drgnx/jobs.toml`; the test
  `xtask/tests/drgnx_pack.rs` (drgnx's own tooling; vordr holds no project's pack) lints it and keeps its machine names out.

## Networked entries and fetch artifacts

`networked_checks` (`jobs.rs`) refuses, with a line number: `hosts` on anything but a stage or a fetch artifact; a
networked entry with `key`, `host` or `features`; a fetch without hosts unless preset `files`; `pinned = "none"`
without `refresh`. `uses_of` reads `at` and `cow`. `kind = "fetch"` is a valid artifact kind.
