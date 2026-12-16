# Store: one way to open, write and back up a store

**The rule.** Every SQLite file of the hub is a *store*. A store has one owner crate, one `urdr::Schema`, one module that
writes each table and one way to open it, which is urdr's. This page is the contract; the rest of the plan (the writer,
the read lane, the checkpoint, the hold of background writes) is in
`docs/specs/drgnx/2026-12-15-store-standard-design.md` of the org folder, and lands batch by batch.

Owner: `urdr`. Conformance: `crates/hub/urdr/tests/conformance.rs`. The owner is the `owner` of the `store` row in
`standards.toml`; no path is written in the scanner. Only `no-sqlite-open` skips the owner's crate (it is the crate that
opens); `one-writer`, `one-door` and `raw-graph-write` scan it as any other, so a urdr file outside the writer modules
of the graph is a finding.

## The store map

The store map is the `[[store]]` rows of `standards.toml`; [`docs/develop/store-map.md`](../store-map.md) is generated
from them, so it cannot drift. A store names its owner crate, its class (`source`, `derived` or `live`), its tables or
graph kinds, the paths of its writer modules and of its schema modules, who allocates its version and what a restart
restores or ends.

```toml
[[store]]
name = "runners"
owner = "leidangr"
class = "source"
db = "jobs.db"
tables = ["job", "attempt"]
writers = ["crates/hub/leidangr/src/runners/"]
migrations = ["crates/hub/leidangr/src/jobs_db.rs"]
version = "the job row's own version, bumped by transition()"
restart = "queued jobs are kept; running attempts end as lost and are requeued by their rule"
```

- A new table has a `[[store]]` row first; a statement that writes it sits in its writer's file. The same table name in
  two databases is two stores, each with its `db`.
- A store that takes over the tables of an older one lists them in `retired = [...]`: only a step of its `migrations`
  modules may write them (the step that moves their rows and drops them), and no other store of the same `db` may own
  one.
- A raw graph write (`entity::create`, `link::add`, `EntityNew`) is made only from the paths in `[raw_graph]`, and a
  lifecycle kind (`kinds`) only from its store's writer.

A table that several stores name (`meta`, which `urdr::schema` makes in every store) may be written from the writer
modules of any of them: the scanner reads SQL text, not the connection it runs on. This leaves no hole: `one-door` keeps
a module from naming another store's file, so a writer module has no connection to another store's `meta`.

## The scan rules

They are enforced by `cargo xtask standards` (`xtask/src/standards/state.rs` and `stores.rs`), on a crate marked `state`
in `[crates]`; for the others the findings are listed with a count until their plan's batch fixes them. Test code (a
`tests/` file, a `#[cfg(test)]` module, a `#[test]` function) is scanned for `no-sqlite-open` only; the other three
rules skip it. A test opens a file through urdr: `open_readonly` to read, `open_fixture` to seed a file or to change a
made store the way an outside writer would, `open_memory` for a database with no file, `open_scratch` for a shipped
file. The test code of the owner crate is not scanned.

| Rule | Fails |
|---|---|
| `one-writer` | SQL that writes a table (`insert`, `replace`, `update`, `delete`, `create`, `alter`, `drop`) outside its store's writer or schema modules; a table no store names; SQL built at run time outside a writer; a raw graph write of a lifecycle kind outside its writer |
| `one-door` | a store's database file name (`db`), or the folder of its files (`dir`: `.join("code")`, `.join("vectors")`), outside its owner's modules |
| `raw-graph-write` | `entity::create`, `update`, `retire`, `link::add`, `retire` or an `EntityNew` outside `[raw_graph]` |
| `no-sqlite-open` | `Connection::open`, `open_with_flags` or `open_in_memory` (from `rusqlite` or `urdr`) outside the owner's crate (the `store` row's `owner`): a store is opened through urdr's `open_store` and `open_readonly` (`open_store` is the schema manager's door, below) |

What the rules do not cover yet, and the batches that close it: who owns the connection after the open
(`Store::spawn` is the target for every writer), the sync level, the checkpoint policy and the pressure measure
(one policy from the schema's class), the hold of background writes for each disk, and the backup paths other than the
two below. A store opened with `Store::spawn` has the thread, the lanes and the pressure gauge of `urdr::Store`.

## Schemas

`urdr::schema` is the one door that opens a store file for writing. A file owner declares one `urdr::Schema` constant beside its tables and registers it
(`inventory::submit!(urdr::schema::Registered(&CHAIN))`):

- `file`: the file kind, exactly as the `db` of its `[[store]]` rows names it;
- `class`: `Source` (the user's only copy), `Live` (runtime state) or `Derived` (made again from a source);
- `base`, `steps`: the oldest number the chain migrates from, and the forward steps to the target (the target is the last
  step's number, else `base`); `create`: the whole schema at the target; `refill`: what fills the store after a rebuild.

What an open does, by number and class: no file is made; the target is kept; between `base` and the target is migrated in
one `BEGIN IMMEDIATE` transaction after a backup (`VACUUM INTO` and `integrity_check`, under
`<data>/backup/pre-<commit>/`), with `foreign_key_check`, `quick_check` and a schema compare against `create` before the
commit; below the base, a failed step or a failed check is a rebuild (backup first for a source or live store, none for
a derived one); a newer file is a rebuild for a live or derived store and a refusal for a source store. At hub start
a source store that a rebuild would empty is refused and left as it is; only `ratatoskr update` with the user's answer
and `ratatoskr store reset NAME` rebuild it. A file of another application (`application_id`) is refused. A backup that
cannot finish is a refusal, never a change.

Each owner gets three generated tests from `urdr::schema_tests!(CHAIN)`: the committed dump `schema/<file>/<N>.sql` is
what `create` makes (`UPDATE_SCHEMA_DUMPS=1` writes it), a file built from every committed dump migrates to a schema equal
to a fresh one, and a second open is `Current`. `cargo xtask standards` adds the static rules:

| Rule | Fails |
|---|---|
| `schema-no-store-row` | a `Schema` whose `file` is the `db` of no `[[store]]` row |
| `schema-dump-missing` | no dump at the target |
| `schema-step-gap` | steps that do not go base+1, base+2, ... |
| `schema-create-changed-without-step` | steps from a base whose dump was never frozen |
| `schema-dump-differs` | a dump whose header names another number than its file |
| `schema-step-outside-owner` | a `Step` literal outside a schema chain and the store's `migrations` modules |

The store map's Schema column is generated from the newest dump of each file. Formats of wire shapes and records still
change in place; only the store files migrate.

## Backup

A copy of a store is urdr's: `urdr::schema` makes the checked copy before a change (`backup/pre-<commit>/`), and
`urdr::graph::backup` makes the nightly copy of `work.db` and the copy a records import makes
(`<hub>/records-backup/<date>/work.db`): `VACUUM INTO` through `<file>.tmp`, an integrity check of the copy, then the
rename (the folder 0700, the copy 0600). No other code copies a store.

## Layers

The layers rows keep the UI crates away from the stores: a UI crate may not depend on `rusqlite` or the hub's storage
crates (`ui-never-waits`).
