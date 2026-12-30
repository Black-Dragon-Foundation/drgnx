# State: one owner, one writer

**The rule.** Every entity with a lifecycle has one store, one writer and a restart story
([AGENTS.md](../../../AGENTS.md), "State: one owner, one writer"). How a store is opened and written, which module writes
which table, and how a schema changes are the [store standard](store.md) (owner `urdr`): the store map is its
`[[store]]` rows, and [`docs/develop/store-map.md`](../store-map.md) is generated from them. This page holds the rules
for the lifecycle of the state itself.

**Doing it right.**

- A transition is a plain `fn transition(…)` taking the transaction. It does not wait, send blocking or `.await`; a
  `Change` is built only inside it.
- Counters and id sources are atomics. A cache is keyed by the store's version, never by an `Instant`.
- Blocking work in `async` code goes to saman's blocking pool or an owner thread.
- A new table has a `[[store]]` row first (see [store](store.md)).

**Enforced by:** the scan rules below (`cargo xtask standards`, `xtask/src/standards/state.rs`), on a crate marked
`state` in `[crates]`; for the others the findings are listed with a count until their plan's batch fixes them. Test code
(a `tests/` file, a `#[cfg(test)]` module, a `#[test]` function) is not scanned. The store rules (`one-writer`,
`one-door`, `raw-graph-write`, `no-sqlite-open`) are scanned by the same code and belong to the `store` row: their
findings read `[store/…]`, and are enforced on the same crates.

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
| `no-global-state` | in hub crates, a `static` holding a `Mutex`, `RwLock` or `RefCell`, `thread_local!` with a `RefCell`, `lazy_static`, `once_cell`, `Box::leak` (atomics are fine) |
| `no-poll` | in hub crates, a timer inside a loop: `sleep`, `sleep_until`, `sleep_blocking`, an interval, `park_timeout`, `timeout(..)`, `.recv_timeout()`, `.wait_timeout()`, `.wait_timeout_while()`, a `.tick()` of an interval (`.tick().await` on any receiver, or `.tick()` on a name bound from `interval(..)` in the function, or in a `select!` arm), a `Deadline::after(CONSTANT)` or `Instant::now() + CONSTANT` that the loop sets again on each turn (a name bound from `stund::Lease::new` or `Schedule::every` carries its reason in its constructor, so its `.tick()` is not a finding); the same in the arms of a `select!`, `select_biased!`, `join!` or `try_join!`. An associated function of a type (`Error::timeout`) makes a value and is not a timer. A timer with a typed reason at the call (below) is not a finding |
| `no-ttl` | in hub crates, a map or list that holds an `Instant` |
| `no-blocking-in-async` | in hub crates, `std::fs`, `rusqlite`, `block_on` and a blocking `recv`, `join` or `wait` in `async` code |
| `blocking-without-token` | in hub crates, a call of a `rustix::fs` function or of a `rustix::net` call that waits for the peer (`connect`, `accept`, `recv`, `send` and kin), or a `.spawn()` or `.output()` with no argument, in code with no `&Blocking` in scope (a parameter of the function, or of a closure around the call): a function that blocks takes the token, so its callers must hold one (`docs/develop/standards/concurrency.md`); eitri (the file primitives) and draugr (the process primitives) make these calls behind a public face that takes the token, so all of eitri and the private functions of draugr are not scanned |
| `sync-transition` | in hub crates, an `async` `transition`, or an `.await`, blocking send, receive or wait inside one |
| `publish-in-transition` | in hub crates, a `Change` built outside `transition` |
| `no-content-length-framing` | a string that is a message's header block ending in `Content-Length: …\r\n\r\n` (also in `format!` and `write!`) outside `crates/hub/vor/`: the framing is `vor::frame` (an HTTP head is not one) |
| `state-owner` | a type a `[[state_type]]` row declares that is not a struct at the top of its `file`, a child module of that file (its tests aside), a `pub` field, a public method that changes it (`&mut self`, or `self` that gives `Self`) and is not one of its `writers`, a trait method of it that changes it, or a writer that is no function of the file. Always enforced: the row is the declaration |
| `act-then-record` | a call of a function that the row's `only_from` names, in its file, outside its one caller (`set_control` only in `acted`) |
| `kept-names-each-field` | a `..` in a pattern of a method `kept` that gives a `Kept`, or such a method that does not take `self` apart with the name of each field: a new field of a view must say whether it comes back after a start ([restore.md](../restore.md)). Always enforced, in every crate |
| `no-blocking-on-plane` | in a file of `[control_plane] entries`, a call of one of its `apis` outside a closure given to one of its `classes` (docs/develop/standards/concurrency.md, "The control plane"). Always enforced |

**State types** (prevention A and C, 2026-12-21). An entity's state type with a lifecycle gets a `[[state_type]]` row in
`standards.toml` in the commit that adds or changes it: `type`, its one module `file`, and the `writers` that may change it
from outside. The scanner checks only the shape (private fields, no child module, the changing methods private or
writers); Rust's privacy then refuses every other write, with no call site to read. A copy that another module holds goes
in a holder type of the owner module (`serve::act::HeldControl`: readers get the record through `Deref`; only `act.rs`
changes it). The first rows: the runner's `Fitness` and `LinkFacts` (leidangr) and the controller record's `HeldControl`
(sleipnir, with `only_from = { set_control = "acted" }`: the record follows the act).

Clippy's `await_holding_lock` and `await_holding_refcell_ref` are denied workspace-wide.

`no-content-length-framing` looks only at the message framing of JSON-RPC, LSP and DAP (a header block that ends in the
length line). An HTTP head is another protocol: it starts with a request or status line and is written by the HTTP
crates, so the rule does not see it.

Owner: `saman`, with `stund` as co-owner (the time crate holds the lease and schedule types a wait goes through).
Conformance: `crates/std/saman/tests/conformance.rs`.

**Why.** The same flaw came back three times: docs against records, settings files against database rows, and the
runners queue's maps against its job folders. In each, one thing's state was kept in several places. One writer per store
is only true if a check fails the day a second one is written.
