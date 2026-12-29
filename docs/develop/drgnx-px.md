# drgnx-px: the relay sidecar

`drgnx-px` (`crates/hub/ferja`) relays a networked container job's TCP connections to its owner's proxy. The
job reaches nothing but the sidecar; the sidecar holds no policy, no resolver and no TLS. It carries each connection
as a stream of frames over its own stdin and stdout, which `podman run -i` joins to the owner (the hub locally, the
job helper on a runner), and the owner hands each stream to the job's proxy.

## Frames

Every frame is a 9-byte header and a payload:

```
u32 stream id (big-endian; the high bit is 0) | u8 kind | u32 payload length (big-endian) | payload
```

| Kind | Way | Stream | Payload |
|---|---|---|---|
| `READY` 0 | sidecar → owner | 0 | JSON `{"version":1,"listen":"<ip:port>"}`, the address the sidecar bound |
| `OPEN` 1 | sidecar → owner | odd | none: a new job connection; or the one byte `KEY_MARK` (`0x4b`): a key request ("Key streams") |
| `DATA` 2 | both | odd | 1–16384 bytes |
| `CREDIT` 3 | both | odd | a u32 (big-endian), never 0: more bytes the receiver may now send on the stream |
| `FIN` 4 | both | odd | none: this side's half-close |
| `RST` 5 | both | odd | none: the stream ends now |
| `BEAT` 6 | owner → sidecar | 0 | none |
| `EVENT` 7 | sidecar → owner | 0 | JSON `{"foreign_source":"<ip>"}` |

Limits (`ferja::frame`): `MAX_DATA` 16384, `MAX_CONTROL` 4096 bytes of JSON, `WINDOW` 262144 bytes of credit per
stream and direction, `MAX_STREAMS` 64.

The decoder (`frame::Decoder`) joins frames split across reads and holds at most one frame's bytes. It judges what a
frame shows on its own, and any of these closes the channel (`frame::Violation`):

- the stream id's high bit set (`HighBit`), checked first; then an unknown kind (`UnknownKind`); then an even id other
  than 0 (`EvenId`: only the sidecar opens streams, with odd ids);
- `READY`, `BEAT` or `EVENT` off stream 0, or any other kind on it (`WrongStream`);
- a length the kind doesn't allow (`Length`), judged from the header before any payload is held;
- a payload of the wrong form (`BadPayload`): `READY` that isn't exactly version 1 and an `ip:port`, an `EVENT` whose
  `foreign_source` doesn't parse as an IP address (it is never passed on as text), a `CREDIT` of 0, an `OPEN` carrying anything but nothing or exactly `KEY_MARK`.

What depends on the channel's state (which streams are open, credit, which side may send a kind) belongs to the relay
core.

## The relay core (`mux`)

`mux::Mux` is the channel's state machine, pure and the same on both ends (`Side::Sidecar`, `Side::Owner`). It steps
one `In` at a time (a received frame, or a local event: an accepted connection, bytes read within the stream's credit,
a local end, bytes drained from the stream's queue, a local reset, a `FIN` or `RST` the writer wrote) and returns what
the shell does (`Out`).

- **Streams.** Ids are odd, from 1, each `OPEN` the highest so far (`H`) plus 2, opened by the sidecar only; the last is
  2³¹−1, and the open after it is `IdsUsedUp`. A stream is closed by both `FIN`s or by an `RST` either way.
- **Closed streams** (RFC 9113 §5.1): their `DATA`, `CREDIT`, `FIN` and `RST` are discarded (`Out::Discarded`), and
  discarded `DATA` still counts against the credit the peer had left (a tombstone; past it, a violation). At most 1024
  tombstones are kept, oldest out first; frames for older streams are discarded uncounted.
- **Credit.** 262144 bytes per stream and direction. A receiver sends `CREDIT` for bytes that left its queue, when the
  queue empties or 64 KiB are uncredited. A `CREDIT` that would raise the sending credit above the window is a
  violation (RFC 9113 §6.9.1), as is `DATA` past the receive credit.
- **The count.** A stream counts toward the 64 from its `OPEN` until the peer's `RST` arrives, this end's `RST` is
  written, or both `FIN`s are in and this end's is written. "Written" means the writer took the frame: it writes
  frames in the order it takes them, each in full, so this end steps on at once, and the peer can't answer the frame
  while this end still counts its stream. A `FIN` held behind its stream's `DATA` keeps it counted. So an `OPEN` a
  freed place allows is always behind the frame that freed it, and a correct sidecar never sends a 65th.
  The owner still refuses an `OPEN` at 64 counted with `RST` and a tombstone; a further `OPEN` while 64 refusals are
  unwritten is a violation (`TooMany`).
- **Control.** `READY` once and first from the sidecar; `OPEN`, `READY` and `EVENT` only from the sidecar, `BEAT`
  only from the owner. A foreign source is reported once per address, at most 10 a second (the `Mux` reads the time the
  shell sets), and at most 256 addresses are remembered; the rest are counted (`EventsCounted`, once a second).
- Local events for a stream that isn't open are no-ops; a local open at 64 counted is `LocalTooMany`, returned rather
  than asserted.

## The writer's order (`pending`)

`pending::Pending` holds what waits for the writer: per stream its `DATA` (at most its credit), one coalesced `CREDIT`
and a held `FIN`; per channel `READY`, one `BEAT`, up to 16 `EVENT`s, and `order`, a FIFO of `OPEN`, `FIN` and `RST`.
`next` gives the frame to write:

- `READY` first; `OPEN`, `FIN` and `RST` in `order`'s FIFO order, so `OPEN`s leave in id order and before anything
  else of their stream; a stream's `DATA` leaves only after its `OPEN`.
- A `FIN` joins `order` only after its stream's last `DATA` is written. An `RST` joins at once and drops the stream's
  waiting `DATA`, `CREDIT` and unwritten `FIN`, but an `OPEN` still in `order` stays ahead of it, so an instant reset
  leaves as `OPEN`, then `RST`. `CREDIT`, `BEAT` and `EVENT` may overtake anything.
- A pass writes `READY` if it waits, then the control that waited when the pass began, then one `DATA` frame for each
  stream with `DATA` waiting. What becomes ready during a pass waits for the next one.

## The shell (`shell`)

`shell::Shell` runs one end over any `AsyncRead`/`AsyncWrite` pair, the same way on both ends, so neither end can
stop the other's pipe:

1. one reader reads the input unconditionally, decodes and steps the `Mux`; it awaits only the read, and what it does
   never blocks (bytes appended to a stream's queue, a task woken, a hook that must not block);
2. one writer owns the output, writes the frames `Pending::next` gives one at a time, and as it takes each `FIN` or
   `RST` steps the `Mux` with `In::Wrote`;
3. two tasks per stream over its consumer (`shell::Consumer`: the job's `TcpStream` in the sidecar, a `DuplexStream`
   in the owner): the queue to the consumer, whose writes become `CREDIT`, and the consumer to `DATA`, never past the
   stream's credit; both are aborted when the stream is dropped;
4. the state sits behind a `std::sync::Mutex` that is never held across an `.await`;
5. logs go through `shell::Log`, 16 KiB that drops lines when full (and then says how many) and never blocks.

A write that makes no progress for 60 s (`shell::STALL`, injectable) ends the channel (`End::Stalled`); on the
sidecar 60 s without a `BEAT` on its monotonic clock does too (`End::BeatLost`). When the channel ends, every stream
still there is aborted.

## The sidecar (`sidecar`, the binary)

```
drgnx-px --listen <ip:port> --job-ip <ip> [--keys NAME]
```

Before anything else it sets `RLIMIT_CORE` to 1 and `PR_SET_DUMPABLE` 0: no core of it is written (a piped
`core_pattern`, as systemd-coredump's, honours a limit of 1 but not 0), and its `/proc` files are root's, so nothing
else in the container reads its memory. Its podman line sets `--ulimit core=1` too.

It binds the listen address with backlog 128 and never `SO_REUSEPORT` (a job running as the same uid could otherwise
bind the port beside it), sends `READY` with the bound address, and accepts while fewer than 64 streams are counted:
the 65th connection waits in the backlog until a stream closes. A connection from any address but `--job-ip` is
closed, and each such address is reported once as an `EVENT` (256 at most). The report is diagnostic: the connection
is closed whether or not it goes out, so an `EVENT` past the 256 addresses or past the 16 that may wait for the writer
is dropped, not counted. Accepted sockets get 64 KiB `SO_RCVBUF`
and `SO_SNDBUF` (the kernel doubles them, and autotuning is off), and `TCP_NODELAY`: the channel's frames are the
batching, and a small write that waits for the job's delayed ACK holds a multiplexed download to one step in 40 ms
(the proxy's upstream sockets have it too). An `RST` either way, or any end of the channel,
closes the stream's job socket with `SO_LINGER {on, 0}`, so the job sees `ECONNRESET`, never a clean end. It runs
on tokio's current-thread runtime; fds 0, 1 and 2 are set non-blocking and driven through `AsyncFd` (never tokio's
blocking stdin); stdout carries frames only, and logs and panics go to stderr. A panic exits 101 at once.

| Exit | Why |
|---|---|
| 0 | stdin ended |
| 1 | bad arguments, stdio that isn't a pipe, or the channel's pipe failed |
| 2 | the listen address, or the `--keys` name, can't be bound |
| 3 | 60 s without a `BEAT` |
| 4 | a violation |
| 5 | a channel write without progress for 60 s |
| 6 | the stream ids are used up |
| 101 | a panic |

The feature `test-hooks` adds `--test-log-frames` (a log line per frame) and `--test-panic-on-beat`; a shipped build
has neither, and refuses them as unknown arguments (exit 1). `sidecar::serve` is the channel the binary runs on its fds 0, 1 and 2, callable on any pipes (the
small-pipe tests run it in-process).

## Key streams

A job with keys reads them through its sidecar (docs/develop/sleipnir.md, "Keys"). With `--keys NAME` the sidecar
binds the abstract Unix socket `@NAME` (a plain name of at most 64 bytes) in its network namespace, which the job
shares, before it sends `READY`: a name already taken (a job can't start before its sidecar's `READY`, but a bind that
fails for any reason) exits 2, so nothing else answers on that name. Each connection to it opens a stream with `OPEN`
and `KEY_MARK`; it is carried like any other stream and counts against the 64.

- Only a keyed channel takes them: a key stream's `OPEN` on a channel started without keys (`Mux::allow_keys` not
  called; the sidecar without `--keys`, the owner's `run`) is a violation (`KeyStreamUnkeyed`) and ends the channel.
- The owner gives a key stream to its `KeySource` (`owner::run_keyed`), never to the proxy, and a proxy stream never to
  the `KeySource`. The stream carries one request: one line of at most `KEY_REQUEST` (512) bytes, UTF-8, ending in a
  newline. Anything longer, or not UTF-8, resets the stream unread. The source's answer (`KeyAnswer`) is sent from the
  memory it was built in (the job helper's `Locked` buffer) and dropped when sent; the stream then ends.
- Every buffer a stream's bytes pass through on either side (the reader's and decoder's, a frame's payload once
  encoded, the writer's, the copy loops') is zeroed (`zeroize`) before it is freed or reused.

Who owns the channel: the job helper, for every job with keys on a runner; the hub's `JobNetwork` for its own container
jobs with a network or keys, which run `owner::run`, or `owner::run_keyed` answered from the hub's keys (a keyed
command job on the hub's machine has a path socket of its own instead, docs/develop/hub.md "Keyed jobs here").

## The owner (`owner`)

The owner's end runs where the job's proxy is (the hub, or a runner's job helper), on the sidecar's stdout and stdin:

- `owner::wait_ready(out, want, limit)` reads exactly the first frame (nothing past it) and wants a `READY` naming
  `want` within `limit` (10 s, `READY_LIMIT`). Otherwise `End::Ready` with the reason: none in time, the relay gone
  before it, another frame first, another address.
- The job helper starts the sidecar's `podman` (and the `podman rm` that ends it) with the environment of its other podman
  calls (`tool_env`: PATH, the home, the runtime folder and the session bus), never an empty one.
- The job helper (`sleipnir job-helper`) logs `the job's proxy was ready after N ms` for each relay that starts. When
  no `READY` comes in time, its error says how long it waited, what stderr held (or that it was empty) and the status
  `podman ps -a` gives the sidecar's container, so a slow podman, a container that never ran and a sidecar that never
  wrote can be told apart.
- `owner::run(out, inp, streams, events, beat, stall, log)` (or `owner::run_keyed` with a `KeySource` as well) then carries the channel on the shell with `Side::Owner`
  and returns how it ended (`End`: `Eof`, also for a pipe error or the sidecar's output ending mid-frame, logged as
  "the relay ended mid-frame"; `Violation`; `Stalled`; `IdsUsedUp`). It sends a `BEAT` every `beat` (10 s); a write
  without progress for `stall` (60 s) ends it. It takes `out` and `inp` by value and drops them before it returns.
- Each `OPEN` becomes a `tokio::io::duplex` of 16 KiB and a `oneshot` pair: one end and the receiver go to the proxy
  on `streams` as a `gleipnir::net::proxy::Relayed` (its `Listener::Streams`), by `try_send`, never awaited (the
  receiver is the proxy's accept loop; `streams` needs room for `STREAMS_ROOM`, 128, and a full or closed channel
  resets that stream). The stream keeps the sender. A reset either way, or the channel's end, drops it at once, and
  the proxy's `gone` drops the connection wherever it is and frees its place. A stream closed by both `FIN`s keeps the
  sender until the proxy lets go of the stream (or the channel ends): the proxy may still be copying the last bytes the
  stream left in its `duplex`, and a `gone` then would cut them off.
- Foreign sources go on `events` as `OwnerEvent::ForeignSource`, also by `try_send`: a full channel counts the drop,
  the count goes out as `OwnerEvent::EventsDropped(n)` before the next event once there is room, and what is still
  counted when `run` returns goes into the log. The sidecar's own count (`EventsCounted`) is logged.
- `owner::Sidecar::start(podman, argv, env)` runs the sidecar's container with its stdio piped; a task reads its stderr
  as it comes into a 4 KiB ring (`Sidecar::stderr`, for a refusal's text), so the sidecar never blocks on it.
  `take_io` gives stdin and stdout to `wait_ready` and `run`. `stop(podman, name, env)` closes stdin (and an untaken
  stdout), waits up to 10 s for the exit, runs `podman rm -f name`, kills what still runs, and answers the exit code
  (a signal `n` as `128 + n`; none when it did not exit in time).

## The hub's networked jobs (`leidangr/src/exec/net.rs`)

`net::prepare_net` starts a networked container job's relay before the job, under Q8 (design §5.2): the sidecar's
image (`image::ensure_image` from `drgnx-px-<arch>-linux-musl` in `Hooks::px_dir`, the hub binary's folder), then
the sidecar **joined with** the host checks (`check_limits`, `netcheck::net_ready`) and the job's image, then
`wait_ready` for `127.0.0.1:3128`, then the job's proxy (`ProxyConfig.max_conns` = `2 * MAX_STREAMS`) on
`Listener::Streams` and `owner::run` in a task; the relay's log lines go to the job's log. A failed check stops the
sidecar and refuses the job with design §6's text. The job's meta records the sidecar's name (`relay`).

The job's watch has a third arm beside the child and the time box: the channel's end (or a graceful hub stop through
`Runner::end_networked`). Either ends the job `infra: proxy`: the sidecar's stderr is read first, then
`JobNetwork::end` removes the job's container with no stop timeout (`rm -f -t 0`: its client had its grace), ends
the channel, whose task holds the sidecar's stdin, so the sidecar exits on its own, and then stops the sidecar
(podman records the job's dependency on it), then the reason (`net::end_reason`: how the channel ended, the sidecar's exit code and its meaning, its last
stderr line) goes to the log and `why`, and the job's process group is killed. The status is `ExecStatus::Infra`
(`infra` on the wire and in the graph's `exec` end). A restarted jobs service doesn't adopt a job with `relay` and no
end: it `podman rm -f -t 0`s the container, ends it `infra: proxy` ("the jobs service restarted, and a networked job can't
keep its relay", and what the user does next) and leaves it out of the sweep's running set, so the sweep removes the sidecar. On a Mac, `net::rootless_connection`
picks the machine's rootless connection from `podman system connection list --format json`.

## Tests

- `src/frame/tests.rs`, `src/mux/tests.rs`, `src/pending/tests.rs`, `src/shell/tests.rs`: the rules on single
  scenarios, pure ([D]).
- `src/orders.rs`: both ends' `Mux` and `Pending` joined by two pipes, with each shell reduced to its local side, its
  consumer, its writer and its reader, run in every order of those steps by `skuld` ([A]): bytes once and in order,
  every `FIN` after its stream's last `DATA`, frames crossing a reset discarded, `OPEN`s in id order, an instant reset
  as `OPEN` then `RST`, never a 65th counted stream at the owner, a full window holding up only its own stream, and
  the sidecar's end taking every stream down with the channel.
- `src/owner/tests.rs`: the owner's end in-process, `duplex`es for the sidecar's stdio and a stand-in sidecar writing
  frames by hand, with gleipnir's proxy behind it where a stream needs one ([C]): a CONNECT relayed to the proxy, the
  `READY` checks, a violation, a 403 while the job keeps sending (the owner's `RST`, the late `DATA` discarded, the
  channel whole), a stall, a partial frame at the end, an events channel nobody reads, `gone` firing however a stream
  ends, and `Sidecar::stop` against a stand-in `podman` that floods.
- `tests/sidecar.rs`: the built binary against a test owner on its stdio ([C]; Linux only, as it binds 127.0.0.2–4):
  the source check, the 65th connection waiting, the bind rules, the buffers, the exit codes, resets reaching the job,
  and a stderr pipe nobody reads.
- `tests/small_pipes.rs` ([C]; Linux): the sidecar (the shell in-process, then the built binary) and the owner's `run`
  with gleipnir's proxy behind it, joined through 4096-byte pipes and a conmon stand-in, one thread that copies each
  input to its output with a blocking write, so one full direction stalls the others as in conmon. 64 streams push
  4 MiB each way at once; streams 1–32 stop reading on the job's side and 33–48 on the upstream's until every one of
  49–64 has finished both ways, checked by sha256. A relay in which one stalled stream holds up the channel never
  gets there and times out. `test/mutations/container-net/` holds two such relays (a reader that awaits a stream's
  consumer, a reader that waits for its frames to be written), each of which turns both tests red.

`tests/small_pipes.rs` and two of `tests/sidecar.rs` need `--features test-hooks`:

```
cargo test -p ferja --features test-hooks
```

## The sidecar's image

`image::image_tar` makes the sidecar's image from the binary alone: a tar of `etc/passwd` (`nobody`, 65534) and `px`
(0755), in a fixed order with mtime 0 and uid/gid 0, so one binary always gives the same bytes. `image::image_ref`
tags it `localhost/drgnx-px:<first 16 hex of sha256(tar)>`: a new binary is a new image, and an old one is never reused
by accident. `image::ensure_image` runs `podman image exists` and, if it fails, `podman import --change 'ENTRYPOINT
["/px"]' - <ref>` with the tar on stdin; podman runs with exactly the environment it is given and is killed when it
outlives its limit. `image::binary_for(dir, podman_arch)` picks `drgnx-px-x86_64-linux-musl` or
`drgnx-px-aarch64-linux-musl` (`amd64`, `arm64`) from a folder.

The binary is static musl. `drgnx runtime build` builds it for the host's architecture (on a Mac, the Linux target of
the same architecture, cross-built with Rust's self-contained musl and `rust-lld`: no C toolchain for Linux) into its
own target folder, and `drgnx runtime install` puts it beside `ratatoskr` as `drgnx-px-<arch>-linux-musl`. `bash
xtask/runner-bundle.sh --arch <arch>` puts it into the runner bundle under the same name. `drgnx-key` is built and installed
the same way beside it, as `drgnx-key-<arch>-linux-musl` (and natively as `drgnx-key`, next to the hub). `drgnx-px --version` prints
`drgnx-px <version>` and starts no relay.

The row `an_imported_image_runs_px` needs rootless podman and `DRGNX_TEST_PX_DIR` (a folder holding the binary as above);
CI's container lane runs it after the bundle step, and its macOS lane only checks that the cross-build works.

## Fuzzing

`px_frames` feeds arbitrary bytes in chunks through the decoder; every frame it returns must re-encode to exactly the
bytes it consumed. `px_owner` feeds arbitrary sidecar output into `owner::run`, which must end in `Eof`, `Violation`
or `IdsUsedUp`. `px_mux` drives both ends' `Mux` and `Pending` with arbitrary inputs and injected frames: every
`Deliver` within what the end credited, never more than the window queued, and no `FIN` before its stream's last `DATA`
or `OPEN` out of id order on the wire ([runtime.md](runtime.md#fuzzing)).
