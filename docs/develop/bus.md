# The change bus

How the hub tells everything that follows a store that the store moved. One crate (`straumr`), one bus per hub, one
owner per store. The design is the org folder's data-flow design (§3, §8); this page is what the code does.

## What goes over it

A store's owner publishes one `Change` per commit, after the commit, from the one `transition` that commits it:

| Field | Meaning |
|---|---|
| `store` | the owner's name: `jobs`, `records` (work.db), `history`, a Hrafn index, `settings` |
| `instance_id` | made with the store's file; a file made again has a new one |
| `version` | one more per commit, durable, never skipped |
| `cause` | optional `(store, version)` of the commit that caused this one: a subscriber applies the change after it has applied the cause |
| `delta` | the entities the commit wrote, typed per store (`jobs {ids}`, `records {ids}`, ...); never their rows |

A subscriber reads the owner for the rest. Nothing on the bus is state.

## Owners

| Store | Owner | Version | Instance |
|---|---|---|---|
| `jobs` | leidangr's job store (`Store::publish_to`) | `urdr::version` in jobs.db | `meta.instance` of jobs.db |
| `records` | urdr's graph writer (`graph::publish`, `WriterOpts.bus`) | the write's `tx` id | `kv.instance` of work.db |
| `streams` | spor's `Store` (`stream_state::transition`, then `Store::publish`) | `urdr::version` `streams` in streams.db | the store's `instance` row |

A stream's change names the streams it moved (`Delta::Streams`); a subscriber reads the store for the rest. The hub's journal
intake is one take and so one change: an editor that types with the hub running sees the change after the hub read its
journal (`streams/events` after the version it knows).

The graph writer reads what a write changed from SQLite's update hook on its own connection, so no writer names rows by
hand: entities by id, every other row as `row:<table>:<rowid>`. A write that touched over 2,000 rows names none; the
store is registered at the new version and every subscriber resyncs once. Whether a write changed a row is SQLite's own
count of changes (`total_changes`), not the hook: the hook does not report a table `WITHOUT ROWID`, and a bookkeeping
table (`entity_vec`, `entity_hist`) names no row on the bus, but a write that changed only those is a write and is
committed. A write with no `req` that changed no row is no version: the writer rolls back its savepoint, its `tx` row too, publishes nothing, and answers the store's head. (A
start task that wrote nothing used to put an empty change on the bus, which a new subscriber read as a move.) A keyed
write keeps its `tx` row, because a repeat replays the answer stored there, so it is a version with no ids.

The stores of the language servers, `servers` (an entry for each server that was asked for, delta kind `servers`) and
`diagnostics` (what servers say by themselves about files of the disk, delta kind `diagnostics`), are the hub's memory
too: their owner is `tulkr::service`.

The stores whose truth is the hub's memory (`machines`, `runners`, `packs`) are `straumr::Volatile` owners (so is `agents`, which says
which rows of [the list of agents](agents-panel.md) changed): the instance is made when the
hub starts, so a subscriber of an earlier hub gets one resync, and the version counts changes since. `machines/list` and
`runners/list` are the reads (`packs/list` for `packs`, delta kind `packs`, the names of the packs that changed); the events `machines-changed` and `runners-changed` are gone. Also on the bus:
`hrafn/<project>` (the code index's published snapshots),
`hrafn-state/<project>` (the root's state: a `Volatile` owner, since the state is the hub's memory and the user's pause;
a pause, a resume, a stop or a change of the reason is one change with the delta kind `state`, from
`muninn::search::project::Inner::announce`; see [hrafn-index.md](hrafn-index.md)) and `settings` (what is in effect
moved).

`explorer` is the folders the editors watch for the Explorer (`explorer/list` with `watch`; [the hub](hub.md)): a
`Volatile` owner (`holl::explorer::watch::Dirs`), one change with the delta kind `folders` (`dirs`) for each burst of
changes in a watched folder, and one for each watched folder of a repository whose git marks changed. The change names
the folder, as path text that keeps every byte of its name ([the hub](hub.md), "The Explorer's listing"); the editor
lists it again. A subscriber that resyncs lists every folder it keeps again.

In the editor one task follows the store `agents` for all windows and views, and the thread of the windows gives the
changes to the one copy of the rows ([the Agents panel](agents-panel.md)).

`disk-pressure/<device>` is the pressure of one disk, the one state that every store on it shares (`urdr::disk`). The disk
is the one owner (a `Volatile`, made when the hub gives a store of the disk a bus) and publishes one change, with the delta
kind `disk_pressure` (`disk`, `state`, `held_by`, `why`, `at_ms`), for each move of the pressure, never a repeat.
Two changes of it join into the newer one. `hub/status` lists the disks that left
`normal` (`disk_pressure`).

`store-pressure/<folder>/<file>` is the pressure of one Hrafn store file (the code store and the vector cache of each
project). The store's own thread is the one owner (a `Volatile`, made when the hub gives the store a bus: `Handle::publish_pressure`)
and publishes one change, with the delta kind `pressure` (`store`, `state`, `why`, `at_ms`), for each move of its
pressure, never a repeat. A pressure fact is the whole state of its store, so two changes of it join into the newer one.
A store that never leaves `normal` publishes nothing. Readers ask the bus for the newest change (`Bus::last`,
`Bus::lasts_of`): `hub/status` (`pressure`, with the age of the move) and `drgnx doctor` do, and no list of stores is
kept anywhere else.

An owner registers its store when its file is open (`Bus::register(store, instance, version)`), so a restarted hub serves
a cursor of the same file again, and a cursor of another file gets one resync. The rings are memory; a restart empties
them, which a subscriber sees as `bus/resync` with `behind` when the store moved while it was away.

## The wire

- `bus/subscribe {cursors}`: this connection follows those cursors from now on (a new call replaces the last). The answer
  is the cursors the hub took. A cursor naming no instance gets one `bus/resync` to the head.
- `bus/unsubscribe`: follow nothing.
- `bus/heads`: every store's newest cursor, the snapshot handle a subscriber that starts from nothing reads from.
- Event `bus/change` (a `Change`) and event `bus/resync` (`{store, reason: behind|instance_changed, head}`).

One pump task per subscribed connection waits on the bus's wake-up (no timer) and queues each delivery to the
connection's outbox. A slow connection costs its own outbox the usual limit; it never delays the owner.

## Waiting is an event, a lease or a schedule

A loop that sleeps and looks again is a poll (`no-poll`, `docs/develop/standards/state.md`). The three allowed waits:

- **an event**: the bus (`bus/subscribe`, or `Live::follow` in the hub), a pidfd, a socket's close, a channel;
- **a lease** (`stund::Lease`): a bounded wait on something that cannot announce itself (a port that does not accept yet),
  with a stated reason, a period and a limit, ending in a typed `Expired`;
- **a schedule** (`stund::Schedule`): a job due every period by its nature (a sweep, a backoff, a heartbeat), with a
  stated reason.

The CLI's `jobs check --wait`, `jobs status` and `jobs log --follow` follow `jobs` on the bus: the hub's event wakes them,
and the period only bounds the wait for what time alone changes.

## Tests

Conformance: `test/conformance/bus/*.jsonl` (the resync of a new subscriber, `bus/heads`, a write to work.db as one
change and a cursor that resumes, a job's moves across a hub restart). Unit and property tests: `crates/hub/straumr/tests`.
