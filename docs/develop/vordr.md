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
reads the embedded ones (`presets/*.toml`, listed in `presets/builtin.rs`). `preset::resolve(pack, stage, entry)` picks
the project's preset by name first (`JobPack::presets`, set by the caller that read `.drgnx/presets/`), then the
built-in one, lets the stage's `env` and `parser` win over the preset's, and inlines the preset into the stage's
entry, so `JobPack::resolve` gives a key that sees a preset change. A stage with `split = "units"` and no `units` of its
own gets the preset's table as its `units` (`split_units`, which refuses a split stage that lists none). A stage with no
`preset` keeps its key. `render_point` turns an output's `point` and a lease's folder into env, argv items and a bind
mount; no job uses it yet (a runner gives a folder by `forseti::outputs::contract`, which has no argv items).

The one `[units]` reader is `lines` (`NAME DIR DEP…`, in `units/`): a tool whose own listing is another shape gets a
`command` in its preset that prints it (the Rust preset pipes `cargo metadata` through `jq`, the Node ones run a
script). The old `cargo-metadata` and `npm-workspaces` readers are refused with that advice. A standards test
(`tests/agnostic.rs`) keeps the runner crates free of tool names.

### Adding a preset

1. Add `presets/NAME.toml` (copy the closest one; every key is listed in `preset.rs`) and one line in
   `presets/builtin.rs`.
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
