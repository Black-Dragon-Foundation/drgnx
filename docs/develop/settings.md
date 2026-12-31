# Settings (contributors)

How drgnx's settings work inside: the files, the layers and how they are applied, and the other data files drgnx
ships, reads or writes. The user's side is [docs/guide/settings.md](../guide/settings.md).

> The runtime's settings standard (`skipan`: TOML files, the levels from built-in to pane, restrictions) is
> [standards/settings.md](standards/settings.md). The hub reads its settings through `skipan` (the next section).

## How the hub reads its settings (`hattr` over `skipan`)

- **Files.** `<config>/settings.toml` (user), `<config>/machine.toml` (machine), the project's
  `<worktree>/.drgnx/settings.toml` (project, the worktree served last) and
  `<config>/projects/<id>/settings.toml` (project-local, never committed; `<id>` is the first 16 hex digits of the
  sha256 of the main checkout's canonical path, `hattr::project::project_id`). The shipped defaults are
  `settings/defaults.toml` (embedded as `DEFAULTS`).
- **Names.** A key is `<area>.<rest>` (`search.battery-gpu`, `runners.jobs-overlay`, `recordings.root`); the runtime
  settings are the `RUNTIME` list in `hattr`. Provider and profile fields stay snake_case.
- **The store.** `hattr::Settings` holds the stack, serves a root (`serve`, which attaches the two project levels),
  keeps the last good values in `runtime.db` (kv) and answers `RuntimeValues`. A file that does not parse or a value of
  the wrong kind is a `Problem` (one notice, the last good value stays).
- **A folder's own project.** `integration_branches_in(folder)` and `flake_proof_runs_in(folder)` answer for the project
  the folder is in, and serve it when nothing did before. They answer an error, never the values of no project, when the
  project's own files cannot be read for that key, when the folder matches two projects, and when git says nothing of a
  folder that is new. The merge queue, the ref watchers, a ledger's branch and the flake proof read them.
- **Overrides.** `config/settings` sets the override level and persists it in `decisions.db` (a source store that an update never makes again; `kv` of `runtime.db` held it before).
  `Settings::set_overrides` is the trusted internal path.
- **Trust.** `hattr::trust::CLASSES` lists the keys a repository's project file may not set (Deny) and the ones that
  must stay inside the project (`search.base`); each skipped key gives one notice. norn's agent deny-list
  (`deny::NAMES`) mirrors the Deny keys, and a test checks it. A `config/settings` override of a trust key is not
  applied at once: it is held (`Settings::ask_overrides`), the call answers `pending`, and the user's UI answers with
  `config/settings-confirm` (`allow` true or false; user class only, so an agent connection gets `not-allowed`).
  Nothing pending is stored in kv. A pending entry expires after `PENDING_WAIT` (120 s) with a notice; expiry is
  checked lazily, at the next `config/settings`, `config/changed` or confirm.
- **Old files.** No code reads an old Lisp `settings.el`; the hub reads only the TOML files above.
- **An edit applies at once.** `settings::watch` (started by `server::run` once the files are open) watches the folder of each
  settings file (`Settings::watched_files`: the user, machine, served project and project-local files) with one
  `dirwatch::Aim`. At each event, and each time a project is served, it looks at the files' stamps
  (`Settings::files_changed`) and reads them again (`Front::refresh_settings`) when one changed. A file that does not
  parse keeps the last good values and gives its notice, as at start. There is no timer. Conformance:
  `settings/a-file-edit-applies-without-a-restart`.
- **A file is taken whole.** A program that saves a file in place makes it empty first. The watch tells each event to
  `hattr::writing::Writing`: from the first change of a file until its close, nothing of the file is taken (the values,
  the problems and the stamp stay), and `settings set` on it is refused with "try again when it is saved". The close is an
  event, so the file is read then. A read looks at `Writing` before and after, so a save that begins or ends during the
  read is seen too. The limits: a program that keeps the file open has its text taken at the close; a file that is a link
  into another folder, and a file that is saved while the hub starts, are read as they are; macOS tells no close, so there
  only a change during the read is seen. A program that removes the file and makes it again leaves a moment with no file,
  and no file means the defaults. Conformance: `settings/a-file-written-in-place-keeps-what-it-held`.
- **A folder that is not there, or goes.** While a file's folder is not there, the nearest folder above it is watched for
  the next name on the way down. A folder that is removed or renamed is an event, and the one made in its place is watched
  from then on. The limit: a folder ABOVE the watched one that is renamed (`mv ~/.config x`) gives the watched folder no
  event, so the files made in the new place are read when a session starts (it looks at the stamps too), not before.
- **The disk keys.** `hattr::disk` defines every `disk.*` key (one decoder each, a role each: `Parent`, `Lowering`,
  `Share`) and `hattr::disk::apply` sets one field of a `forseti::disk::policy::RawPolicy`. Its `rules()` deny every key
  that is not `Lowering` at the `project` level (one notice per skipped key), and `norn::options::deny` has the prefix
  `disk.`, so an agent's `work op=setting_change` never sets one. The resolver is `leidangr::runners::disk_policy::policy_for`:
  each parent key at its own level, then the `disk.machine` table of the runner's name, then each project's child values
  (only a value whose level is `project` or `project-local`), clamped inside the parent's. The policy keeps its notices.

## The editor's settings (`app/src/settings.rs`)

The editor's keys (`ui.zoom`, `ui.theme`, `ui.scroll.*`, `editor.wrap`, `editor.wrap-languages`, `keys.profile`, `font.<role>.family|size|weight|italic|line-height`) are `[[setting]]` tables in
`settings/defaults.toml`: a name, a kind (`bool`, `int`, `float`, `str`, `list`), a default, an optional `min` and `max`
for a number, and a doc. `skipan::define_shipped` reads them, so the hub and the editor define the same keys from the same
data. The font rows must equal `stafr::FontSettings::default()` (a test holds them).

**The page's two methods** (the class `user`). `settings/list {project?, cursor?, limit?}` gives every key with facts,
by key, a page at a time (200 rows, at most 256): the facts, the value in effect, what each level says (the winner first,
with its file and line; the shipped value last), the levels that cannot take the key with the reason, and the files of
those levels that cannot be read. A program of an agent may read it. `settings/unset {key, level, project?}` takes a
key out of one level's file and keeps the comments and the other lines; a key that is not there gives the same answer
and writes nothing; `project` follows the trust table as `set` does, and a file that does not parse is refused and
stays as it is.

**What a key says about itself** (`skipan::Facts`, read with `Settings::facts(key)`), for the settings page. A table
also needs `title`, `group` (one of `skipan::GROUPS`) and `reach` (`app`: one value for all projects; `project`: a
project can have its own). `words` (what a search finds too), `unit` and `choices` (`[{value, words}]`, then any other
value is refused) are optional. A table with a field missing is refused with the key's name. The hub's own keys have
the same facts in `crates/hub/hattr/src/facts.rs` (one row for each key of `RUNTIME`; `disk.*` in `disk.rs`); a test
holds the lists together, so a new key without its facts fails.

- **The hub is the one writer.** `settings/set` takes these keys at the user, machine, project and project-local levels,
  as it takes a runtime setting, and checks the value by the definition (the range included). The hub itself reads none of
  them.
- **A change is announced.** `hattr::Settings::recompute` compares the editor's values as well as the runtime ones, so a
  `settings/set` of an editor key, or a hand edit of the file, is one change of the bus store `settings`.
- **The editor reads, never writes.** It attaches the user and machine files (`skipan::USER_FILE`,
  `skipan::MACHINE_FILE`) read-only, skips the keys that are the hub's, and reads the files again when the bus announces
  a change (`erindi::Hub::follow(["settings"])`, on the work pool, not the UI thread). A user command (a zoom step)
  calls `settings/set`; its result shows when the bus says so.
- **No hub.** The change is applied at once as the editor's own override level (memory), with one notice (`tidindi`) that
  it is not saved. The override stays for the session.
- **Project levels.** The editor does not read a project's `.drgnx/settings.toml` or its project-local file yet: the
  project id is minted by the hub, and no wire method names it for a root.

## The page

`app/src/settings/view.rs` is the state of the open pages and the one writer of their models; `page.rs` draws them
and names no setting; `find.rs` is the search. A page asks `settings/list` for its window's project, all pages of the
cursor in one task, and asks again when the bus store `settings` changes and after each write. It never writes a
file: `settings/set` and `settings/unset` go to the hub. With no hub the rows come from `skipan` in the editor.

## The stream level

A stream (see [streams.md](streams.md)) has its own settings, the most specific level. `spor` keeps them in its store
(`stream_setting`), written only by `streams/setting-set` through the one `transition`; a fork copies the parent's
settings. The hub does not load them into `skipan`: `spor` reads its own rows, for example `coarse_above` (the log size
above which a take is coarse), and falls back to the project value when a stream has none. A user may set any stream key;
an agent may not (the conformance scenario `streams/settings-set-user-only`).

## Data files

Every data file drgnx ships, reads or writes is TOML. Each has a `schema` number (a file of another number is refused
with its name) and one typed reader in its owner crate, which refuses an unknown key with its path and line. No file is
evaluated. The scanner rule `no-lisp-data` (`cargo xtask standards`, a full run) refuses a Lisp data file (`.eld`,
`.elc`) anywhere in the tree.

| Kind | Owner | File |
|---|---|---|
| settings | `skipan`, `hattr` | `settings/defaults.toml`, `<config>/settings.toml` and the other levels above |
| UI tokens and themes | `mot` | `crates/std/mot/themes/tokens.toml`, `dark.toml`, `light.toml`, `high-contrast.toml` |
| key profiles, the user's keys | `lykill` | `crates/std/lykill/keys/*.toml`, `<config>/keys.toml` |
| the rule pack, the gate policy files | `vordr::pack`, `stjorn::orch::policy` | `etc/orch/drgnx-default.toml`; `test/affected.toml`, `test/frozen.toml`, `test/flaky.toml` |
| trusted folders | `fylgja::trust` | `<state>/trusted-folders.toml` |
| a project's shared searches | `muninn::search::saved` | `.drgnx/searches.toml` |
| language pack manifests | `skald::manifest` | `packs/*/pack.toml` |
| the pack lock; an installed pack's record | `skald::lock`, `skald::installed` | `<config>/drgnx.lock.toml`, `<data>/packs/NAME/source.toml` |
| debug adapters | `skyggna::adapters` | the `adapters` of `packs/*/pack.toml` |
| file icons | kept for the file view (`holl/src/view/icons.rs`, not compiled) | `etc/icons/files.toml` |
