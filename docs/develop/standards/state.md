# State: one owner, one writer

**The rule.** Every piece of hub state has one store, one module that writes it and a restart story
([AGENTS.md](../../../AGENTS.md), "State: one owner, one writer"). The store map is the `[[store]]` rows of
`standards.toml`; [`docs/develop/store-map.md`](../store-map.md) is generated from them, so it cannot drift. A store names its
owner crate, its class (`source`, `derived` or `live`), its tables or graph kinds, the paths of its writer modules and of
its schema modules, who allocates its version and what a restart restores or ends.

**Doing it right.**

```toml
[[store]]
name = "jobs"
owner = "leidangr"
class = "source"
db = "runtime.db"
tables = ["rq_job", "rq_attempt"]
writers = ["crates/hub/leidangr/src/runners/job/store.rs"]
migrations = ["crates/hub/vitni/src/runtime_db.rs"]
version = "the table's own counter"
restart = "queued jobs are kept, running ones end as `lost`"
```

- A new table has a `[[store]]` row first; a statement that writes it sits in its writer's file. The same table name in
  two databases is two stores, each with its `db`.
- A store that takes over the tables of an older one lists them in `retired = [...]`: only a step of its `migrations`
  modules may write them (the step that moves their rows and drops them), and no other store of the same `db` may own
  one.
- A raw graph write (`entity::create`, `link::add`, `EntityNew`) is made only from the paths in `[raw_graph]`, and a
  lifecycle kind (`kinds`) only from its store's writer.
- A transition is a plain `fn transition(…)` taking the transaction. It does not wait, send blocking or `.await`; a
  `Change` is built only inside it.
- Counters and id sources are atomics. A cache is keyed by the store's version, never by an `Instant`.
- Blocking work in `async` code goes to saman's blocking pool or an owner thread.

**Enforced by:** the scan rules below (`cargo xtask standards`, `xtask/src/standards/state.rs` and `stores.rs`), on a crate
marked `state` in `[crates]`; for the others the findings are listed with a count until their plan's batch fixes them.
Test code (a `tests/` file, a `#[cfg(test)]` module, a `#[test]` function) is not scanned.

**Timers: the typed reason.** "Events, not timers" ([AGENTS.md](../../../AGENTS.md)) allows a timer only where no event
source can exist. `no-poll` checks that: a timer in a loop is a finding unless the call carries a line comment with the
class of its reason and why no event exists, on the call's line or in the comment block directly above it:

```rust
// timer: peer-may-vanish — a client that stops reading sends no notice; a write with no progress is stuck
r = clock::timeout(STUCK_AFTER, w.write(rest)) => r,
```

The classes are `deadline` (a bound that the user or a protocol sets: a request or reply limit, a grace period, a quiet
period that closes a burst), `user-schedule` (a schedule the user set) and `peer-may-vanish` (a peer, a thread or a link
that can stop with no notice). An unknown class, no reason or another comment is a finding. A loop that wakes on a constant
interval to look at state is never one of these: wait on the event (a pidfd, inotify, a channel, the bus).

**`state_later`.** A `state` crate whose `no-poll` findings are ticks that an event can replace lists the rule in its
`[crates]` row: `state_later = ["no-poll"]`. Its findings are then counted in the output and not enforced, the other
state rules stay enforced on the crate, and a crate with no entry fails on a new finding. The plan that owns the ticks
fixes them and drops the entry. An entry whose rule has no finding is itself a finding (`xtask standards` of the whole
tree), so the list can only shrink.

**The idle minute.** `crates/hub/ratatoskr/tests/idle_minute.rs` is the run-time proof: a hub on the test clock lives one
virtual minute with no client work, and every origin it wakes is in a table with its timer class and why (`ALLOWED`) or
in a table of ticks that a plan still owns (`DEBT`); it sends no frame and writes no file.

A table that several stores name (`meta`, which `urdr::schema` makes in every store) may be written from the writer
modules of any of them: the scanner reads SQL text, not the connection it runs on. This leaves no hole: `one-door` keeps
a module from naming another store's file, so a writer module has no connection to another store's `meta`.

| Rule | Fails |
|---|---|
| `one-writer` | SQL that writes a table (`insert`, `replace`, `update`, `delete`, `create`, `alter`, `drop`) outside its store's writer or schema modules; a table no store names; SQL built at run time outside a writer; a raw graph write of a lifecycle kind outside its writer |
| `one-door` | a store's database file name (`db`), or the folder of its files (`dir`: `.join("code")`, `.join("vectors")`), outside its owner's modules |
| `raw-graph-write` | `entity::create`, `update`, `retire`, `link::add`, `retire` or an `EntityNew` outside `[raw_graph]` |
| `no-global-state` | in hub crates, a `static` holding a `Mutex`, `RwLock` or `RefCell`, `thread_local!` with a `RefCell`, `lazy_static`, `once_cell`, `Box::leak` (atomics are fine) |
| `no-poll` | in hub crates, a timer inside a loop: `sleep`, `sleep_until`, `sleep_blocking`, an interval, `park_timeout`, `timeout(..)`, `.recv_timeout()`, `.wait_timeout()`, `.wait_timeout_while()`, a `.tick()` of an interval (`.tick().await` on any receiver, or `.tick()` on a name bound from `interval(..)` in the function, or in a `select!` arm), a `Deadline::after(CONSTANT)` or `Instant::now() + CONSTANT` that the loop sets again on each turn (a name bound from `stund::Lease::new` or `Schedule::every` carries its reason in its constructor, so its `.tick()` is not a finding); the same in the arms of a `select!`, `select_biased!`, `join!` or `try_join!`. An associated function of a type (`Error::timeout`) makes a value and is not a timer. A timer with a typed reason at the call (below) is not a finding |
| `no-ttl` | in hub crates, a map or list that holds an `Instant` |
| `no-blocking-in-async` | in hub crates, `std::fs`, `rusqlite`, `block_on` and a blocking `recv`, `join` or `wait` in `async` code |
| `blocking-without-token` | in hub crates, a call of a `rustix::fs` function or of a `rustix::net` call that waits for the peer (`connect`, `accept`, `recv`, `send` and kin), or a `.spawn()` or `.output()` with no argument, in code with no `&Blocking` in scope (a parameter of the function, or of a closure around the call): a function that blocks takes the token, so its callers must hold one (`docs/develop/standards/concurrency.md`); eitri (the file primitives) and draugr (the process primitives) make these calls behind a public face that takes the token, so all of eitri and the private functions of draugr are not scanned |
| `sync-transition` | in hub crates, an `async` `transition`, or an `.await`, blocking send, receive or wait inside one |
| `publish-in-transition` | in hub crates, a `Change` built outside `transition` |
| `no-sqlite-open` | `Connection::open`, `open_with_flags` or `open_in_memory` (from `rusqlite` or `urdr`) outside `crates/hub/urdr/`: a store is opened through urdr's `open_store` and `open_readonly` (`open_store` is the schema manager's door, below) |
| `no-content-length-framing` | a string that is a message's header block ending in `Content-Length: …\r\n\r\n` (also in `format!` and `write!`) outside `crates/hub/vor/`: the framing is `vor::frame` (an HTTP head is not one) |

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

The layers rows keep the UI crates away from the stores: a UI crate may not depend on `rusqlite` or the hub's storage
crates (`ui-never-waits`). Clippy's `await_holding_lock` and `await_holding_refcell_ref` are denied workspace-wide.

`no-content-length-framing` looks only at the message framing of JSON-RPC, LSP and DAP (a header block that ends in the
length line). An HTTP head is another protocol: it starts with a request or status line and is written by the HTTP
crates, so the rule does not see it.

Owner: `saman`, with `stund` as co-owner (the time crate holds the lease and schedule types a wait goes through).
Conformance: `crates/std/saman/tests/conformance.rs`.

**Why.** The same flaw came back three times: docs against records, settings files against database rows, and the
runners queue's maps against its job folders. In each, one thing's state was kept in several places. One writer per store
is only true if a check fails the day a second one is written.
