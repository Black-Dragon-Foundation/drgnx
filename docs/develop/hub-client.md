# The editor's hub client (`erindi`)

`crates/core/erindi` is how the editor talks to the hub. It is async and it is separate from the hub's blocking client
(`holl::client`, the CLI's): `standards.toml` forbids a dependency of `erindi` on `ratatoskr`, and on every store
crate (the UI never waits on a database).

## Shape

One I/O task owns the connection, the table of calls, the bus cursors and the link's state. The UI thread only:

- queues a call (`Hub::call`). It never waits: a full queue is refused at once with `Kind::Refused`;
- reads the state (`Hub::state`, `Hub::watch_state`);
- takes bus deliveries from a receiver (`Hub::follow`).

`Hub::open` returns at once; the link dials in the background.

## The proof

The socket's folder must be a real folder of this user's with no access for others. The cap is read through that folder.
The editor sends nothing but its `hello` until the hub has proved that it holds the cap. A hub that does not is
`DialFailure::ProofMismatch`: no key, no call and no params go to it.

## State

`State` is the only state type: `Connecting`, `Handshake`, `Ready { hello }`, `Mismatch { ours, theirs, hello }`,
`Backoff { retry_at, why }`, `GaveUp { why }`, `Closed { why }`. Every state but `Ready` has a typed reason. `Mismatch`
is a proven hub of another build than `Opts::commit` (the hub's `hello.runtime.commit`); with no `Opts::commit` (a dev
build, a test) the check is skipped. In `Mismatch` only `status`, `ping` and `restart` go, every other call (also one
queued before the proof) is `Kind::Refused`, and nothing is subscribed. The machine (`redial.rs`) is pure and has
the property test. Delays go 1 s, 2 s, 4 s ... up to 30 s; after 600 s waited the link gives up (`Hub::retry` starts it
again). A lost `Ready` connection starts the delays over.

A reader that keeps a copy of the state takes the receiver first (`Hub::watch_state`), reads its first state from that
receiver (`borrow_and_update`), and waits on the same receiver. `watch_state` counts the present value as seen, so a change
between a read of `Hub::state` and a later `watch_state` is never told. The editor's cell (`app/src/models/hub.rs`) is made
so. Code that waits for what the pages show looks at the cell, not at the link.

## Calls

Calls queue in order and are sent after the proven `hello`. Each call ends exactly once: answered, answered with an error,
timed out, or lost with the connection (`route.rs`, with the property test). A late answer is dropped. The answer is
decoded into the wire's type from `runstav`; an unknown key or a wrong kind is `Kind::Internal`.

**A question belongs to one connection.** The link may be lost and ready again before a reader looks at its state. A
reader that keeps a question, an answer or a watch keeps the number of its connection with it (`Hub::connection`, one more
with each proven connection) and compares that number: on another one the question is asked again. The state says that a
connection is gone before a caller learns that its call is lost with it. In the editor quick open, the Explorer's listings
and watches and the index's state do this.

## The bus

`Hub::follow(&["settings"])` subscribes. On each connection (the first and every redial) `bus/subscribe` goes before any
queued call, with the cursors kept (`bus.rs`). The hub resumes from them, or answers with one `bus/resync`. A change of
another instance than the cursor's, or not newer than it, is never delivered.

`Hub::heads(&["settings"])` is the latest-only reader. The follow state is one `watch` map, store to `Head { cursor,
resyncs }`, written only by the I/O task (`Follow::apply`): a change moves the cursor, a resync sets it to the hub's head
and adds 1 to `resyncs`. `Heads::changed()` wakes once for a burst of changes and returns the newest heads; `latest()`
does the same without waiting. A reader reads the store at that version or newer, so a burst costs one read, and a
resync is never lost in the coalesce (the count shows it). A new editor starts at `Cursor::start`: its first delivery is
one resync to the head.

## The editor channel

On each connection `subscribe` goes right after `bus/subscribe` and before any queued call, and `hello` carries
`Opts::session`. The hub then sends requests to the editor as events: `pair-apply`, `pair-read`, `pair-reconcile`,
`pair-drop`, `settings/proposed`, `settings/explain`, and the rest of its editor feed. `Hub::take_directed()` (once) gives
the receiver of `Arrived { link, what: Directed }`; an event with another name, or one whose data is not its method's
shape, is `Directed::Other { event, data }`. `link` is the number of the connection the request came on.

The channel has one state (`directed.rs`, one writer `Channel::step` on the I/O task): `Off` (no connection, or the hub
did not take `subscribe`), `Asked { link }`, `On { link }`. A request is handed over only in `On`; one that comes while
`Asked` is dropped (the hub's pair door covers it: a write ends by its time to live and `pair-reconcile`). A lost
connection is `Off`; each `Ready` asks again. The receiver's queue holds `Opts::directed_cap` (1024) requests; one more is
dropped and counted (`Hub::directed_dropped()`).

## Pushed job logs

A connection that sent `subscribe` and `exec/log/subscribe` hears three events for the job: `exec/log-chunk`, `exec/log-resync`
and `exec/log-end` (docs/develop/hub.md, "The log feed"). They go to that connection only, and the chunks of a log
arrive before the answer of the subscribe. A client that makes calls while it follows must keep the events that come
while a call waits (`Client::call_keeping`); `Client::call` drops them.

## No hub

When there is no socket, `drgnx ensure` runs once (`Opts::ensure` names the binary), in a blocking task, with a clean
environment, which carries the editor's profile (`DRGNX_PROFILE`), so the hub it starts is the profile's own. The editor
option `--no-ensure` sets no binary, so no hub is started. The first frame never waits for it. The link goes on dialling by its backoff.

The link also waits for the hub by an event (`appears.rs`). The OS watches the nearest folder that exists of the socket's
path (`eitri::watch`, the watch standard: one OS watch instance for the process, and each watch is a subscriber of it). When the socket, its cap
file or a folder on the way to them appears, the link dials at once: in `Backoff`, whatever the delay says, and in
`GaveUp`, so a hub that starts after the 600 s is found without `Hub::retry`. The backoff timer stays as the fallback
(where the OS gives no watch). With no hub and no change in the folder nothing wakes: there is no poll. `Hub::dials`
counts the dials, for the idle row.

## Idle

With no call in flight a `Ready` link waits on nothing timed: it wakes only for the socket or a command.
