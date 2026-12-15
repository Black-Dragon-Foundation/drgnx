# The editor's hub client (`erindi`)

`crates/core/erindi` is how the editor talks to the hub. It is async and it is separate from the hub's blocking client
(`ratatoskr::client`, the CLI's): `standards.toml` forbids a dependency of `erindi` on `ratatoskr`, and on every store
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

`State` is the only state type: `Connecting`, `Handshake`, `Ready { hello }`, `Backoff { retry_at, why }`,
`GaveUp { why }`, `Closed { why }`. Every state but `Ready` has a typed reason. The machine (`redial.rs`) is pure and has
the property test. Delays go 1 s, 2 s, 4 s ... up to 30 s; after 600 s waited the link gives up (`Hub::retry` starts it
again). A lost `Ready` connection starts the delays over.

## Calls

Calls queue in order and are sent after the proven `hello`. Each call ends exactly once: answered, answered with an error,
timed out, or lost with the connection (`route.rs`, with the property test). A late answer is dropped. The answer is
decoded into the wire's type from `runstav`; an unknown key or a wrong kind is `Kind::Internal`.

## The bus

`Hub::follow(&["settings"])` subscribes. On each connection (the first and every redial) `bus/subscribe` goes before any
queued call, with the cursors kept (`bus.rs`). The hub resumes from them, or answers with one `bus/resync`. A change of
another instance than the cursor's, or not newer than it, is never delivered.

## Pushed job logs

A connection that sent `subscribe` and `exec/log/subscribe` hears three events for the job: `exec/log-chunk`, `exec/log-resync`
and `exec/log-end` (docs/develop/hub.md, "The log feed"). They go to that connection only, and the chunks of a log
arrive before the answer of the subscribe. A client that makes calls while it follows must keep the events that come
while a call waits (`Client::call_keeping`); `Client::call` drops them.

## No hub

When there is no socket, `ratatoskr ensure` runs once (`Opts::ensure` names the binary), in a blocking task, with a clean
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
