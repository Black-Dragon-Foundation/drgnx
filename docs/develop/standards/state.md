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
- A raw graph write (`entity::create`, `link::add`, `EntityNew`) is made only from the paths in `[raw_graph]`, and a
  lifecycle kind (`kinds`) only from its store's writer.
- A transition is a plain `fn transition(…)` taking the transaction. It does not wait, send blocking or `.await`; a
  `Change` is built only inside it.
- Counters and id sources are atomics. A cache is keyed by the store's version, never by an `Instant`.
- Blocking work in `async` code goes to saman's blocking pool or an owner thread.

**Enforced by:** the scan rules below (`cargo xtask standards`, `xtask/src/standards/state.rs` and `stores.rs`), on a crate
marked `state` in `[crates]`; for the others the findings are listed with a count until their plan's batch fixes them.
Test code (a `tests/` file, a `#[cfg(test)]` module, a `#[test]` function) is not scanned.

| Rule | Fails |
|---|---|
| `one-writer` | SQL that writes a table (`insert`, `replace`, `update`, `delete`, `create`, `alter`, `drop`) outside its store's writer or schema modules; a table no store names; SQL built at run time outside a writer; a raw graph write of a lifecycle kind outside its writer |
| `one-door` | a store's database file name (`db`) outside its owner's modules |
| `raw-graph-write` | `entity::create`, `update`, `retire`, `link::add`, `retire` or an `EntityNew` outside `[raw_graph]` |
| `no-global-state` | in hub crates, a `static` holding a `Mutex`, `RwLock` or `RefCell`, `thread_local!` with a `RefCell`, `lazy_static`, `once_cell`, `Box::leak` (atomics are fine) |
| `no-poll` | in hub crates, `sleep` or an interval inside a loop |
| `no-ttl` | in hub crates, a map or list that holds an `Instant` |
| `no-blocking-in-async` | in hub crates, `std::fs`, `rusqlite`, `block_on` and a blocking `recv`, `join` or `wait` in `async` code |
| `sync-transition` | in hub crates, an `async` `transition`, or an `.await`, blocking send, receive or wait inside one |
| `publish-in-transition` | in hub crates, a `Change` built outside `transition` |
| `no-sqlite-open` | `Connection::open`, `open_with_flags` or `open_in_memory` (from `rusqlite` or `urdr`) outside `crates/hub/urdr/`: a store is opened through urdr's `open_store` and `open_readonly` (the one place that resets a file of another schema) |
| `no-content-length-framing` | a string that is a message's header block ending in `Content-Length: …\r\n\r\n` (also in `format!` and `write!`) outside `crates/hub/vor/`: the framing is `vor::frame` (an HTTP head is not one) |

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
