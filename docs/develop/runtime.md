# The runtime workspace and the conformance harness

`runtime/` is drgnx's Rust workspace: Ratatoskr, the agent runtime, and the crates it is built from. 
drgnx is Rust. Until prebuilt binaries exist, install.sh and `drgnx update` build it from source.

## The workspace

```
runtime/
  Cargo.toml        workspace: members = ["conformance", "crates/*"], exclude = ["fuzz"], resolver 3
  Cargo.lock        committed; every build is --locked
  deny.toml         the supply-chain policy (cargo deny check)
  conformance/      domr, the harness below
  crates/           the runtime's crates (one directory each)
  fuzz/             cargo-fuzz targets: its own workspace, nightly only
```

- **MSRV 1.95**, edition 2024, `license = "GPL-3.0-or-later"` on every crate of ours. There is no
  `rust-toolchain.toml`: distro cargo ignores it.
- **Dependencies** are declared once in `[workspace.dependencies]`; a crate writes `x.workspace = true`. A new
  dependency needs a line in its commit message saying which job it does and what it adds to `cargo tree`.
- **Release profile:** `strip = true`, `lto = "thin"`, `panic = "unwind"` (a panicking task must not end every
  session).
- **`cargo deny check`** runs all four sections (advisories, licenses, bans, sources) on every push and daily. `deny.toml`
  bans OpenSSL and native-tls (one TLS stack), async-std and smol (one runtime), `h2` (HTTP/1.1 only) and `aws-lc-sys`
  (the ring provider), and denies yanked, unmaintained and unsound crates; an exception is an explicit, dated `ignore`.
  The licence exceptions are Loro's three MPL-2.0 collection crates (`im`, `sized-chunks`, `bitmaps`; the edit history),
  each named in `deny.toml` with its reason.

### Crate names

| Name | What it is |
|---|---|
| `ratatoskr` (binary `ratatoskr`, symlink `rtsk`) | the runtime: the hub protocol's server |
| `runstav` (formerly `drgnx-proto`) | the hub protocol's contract: wire types, strict lines, typed decode, proofs, paths ([below](#runstav-the-contract)) |
| `urdr` | the SQLite store; self-contained, its public API names no drgnx type. `urdr::graph` is the generic graph store of `work.db` schema 7 (the one writer, entities and links with history, walks, search, the read pool, backup, export, excise; [store.md](store.md)): kinds, link names and policy are the caller's |
| `draugr` (formerly `drgnx-proc`) | spawning (explicit environments, own process groups, one exit) and the orphan reaper ([hub.md](hub.md#ratatoskrs-children-draugr)); passed fds, the pinned spawner and the git runner ([below](#draugr-passed-fds-and-git)) |
| `gleipnir` | the sandbox: the spec and its validation, bwrap, Landlock, seccomp, Seatbelt, the relay and the CONNECT proxy; self-contained ([gleipnir.md](gleipnir.md)) |
| `eitri` | file access that never follows a link: opens pinned by fd, bounded reads, writes by rename, root-owned programs; generic, used by `gleipnir` and `draugr` ([below](#eitri-no-link-file-access)) |
| `brokkr` | the plugin host: plugin manifests, the approval hash, the install scan, the agent-tools WIT world, and the WASM host (wasmtime 48) that runs plugins on a guest runtime of its own ([plugins.md](plugins.md)) |
| `gleipnir-escape` | test tooling, never shipped: the probe binary and the escape harness ([gleipnir.md](gleipnir.md), "Proving it") |
| `mimir` | a tools-only MCP server for both protocol eras (`initialize`, and the stateless 2026-07-28) and the bridge's redial; self-contained, pure Rust |
| `norn` | `work.db`'s coordination writer, its readers and the 16 coordination tools on `mimir` ([coordination.md](coordination.md)); drgnx's policy over `urdr::graph` (closed kinds and links, the personal-notes deny-list, scopes, grants, trust marking, projects), the schema 6 → 7 migration, the tracker and its tools ([store.md](store.md)); pure Rust but for urdr's bundled SQLite, so off the Android cross-check |
| `bifrost` | the gateway: admission, tokens, chain fallback, the SSE usage scanner, budget, the HTTP/1.1 upstream client over rustls; self-contained (certificate checks behind its default feature `platform-verifier`). Rust but for `ring`'s C and assembly, so its cross-checks stub the C compiler as urdr's do (below) |
| `hrafn` | search and the indexer |
| `hrafn-embed` | Hrafn's embedding side: the pinned model table, the model cache's checks and the built-in embedder; pure Rust, no C, builds for Android ("Hrafn" below) |
| `hermod` | an ACP client on `agent-client-protocol-schema`'s types and runstav's line codec (no SDK role framework): stamped updates, message ids, fork at a message, exactly-once exit; generic (agent system part 1, Task 1) |
| `saga` | the org folder's record formats (plans, ledgers, DEFERRED, the build board, `board.org`) parsed and rendered back byte-exact, turned into graph operations; pure, `pulldown-cmark` for Markdown (agent system part 1, Tasks 5, 6, 14) |
| `forseti` | the scheduler core: the job model, priority, admission, the memory cap, the machine controller, kill classes, expected times, placement and fairness; pure, `serde` only, shared by the hub, the runners and jobq ([forseti.md](forseti.md)) |
| `hofr` | the protocol between the hub and its runners: the frames, their wire and `PROTO_VERSION`; pure ([sleipnir.md](sleipnir.md#the-protocol)) |
| `sleipnir` | the runner: the Linux machine probe and runner contract, process start times, the executor; its `linux` and `sync` features are blocking, never tokio, so jobq takes them ([sleipnir.md](sleipnir.md)) |
| `vegvisir` | the Work space's map core: its model (items in six layers, edges, chains, overlaps, needs-you) and its layout, stepped by typed events with effects out; pure, `serde` only ([work-space.md](work-space.md)) |
| `vor` | a Debug Adapter Protocol client: framing, requests matched to answers, events and reverse requests, types generated from the protocol's schema; generic, used by the hub's debug sessions ([debugging.md](debugging.md)) |
| `vordr` | the orchestration gates' pure core: a job's log as rows with failure classes, facts, evidence, the rule pack; pure, `serde` only ([orchestration.md](orchestration.md)) |
| `stund` | the time source the crates' timers read: tokio's, or a virtual clock a test installs ([below](#virtual-clocks-drgnx-clock)); tokio only |
| `hlaup` | a file written or copied and then run, never busy (ETXTBSY): the writing on a thread with a private file table ([below](#files-written-and-then-run-drgnx-exe)); libc only |
| `skuld` | test support, never shipped: every order of a pure core, and the one real-time wait Rust tests may use ([below](#every-order-skuld)); crates name it under `[dev-dependencies]` only |
| `heimdall` | the CDP broker's pure part: envelope parsing over `serde_json`'s `RawValue` (params never re-encoded), routing one browser connection between the agent and the hub by session owner, the refusal list, downloads, cleanup when the agent goes, and the pipe's NUL and frame codecs; no I/O, std and serde only, built for Android too ([hub.md](hub.md#the-cdp-broker)) |
| `drgnx-px` | a networked container job's relay sidecar: the channel's frames, its pure state machine and writer order, the shell both ends run, the `drgnx-px` binary, and the owner's end on gleipnir's proxy; tokio current-thread, libc ([drgnx-px.md](drgnx-px.md)) |
| `domr` (formerly `drgnx-conformance`; lives in `crates/hub/conformance/`) | the conformance harness (this page) |

The protocol is still called "the hub protocol", and the socket, cap and lock files keep their `hub-HASH.*` names.

### Building

Build only with `--locked`, and cap the build's memory and jobs on a small machine (a build that is not capped has run a
machine out of memory):

```bash
cargo build --locked --manifest-path Cargo.toml -j 2
cargo test  --locked --manifest-path Cargo.toml -j 2
cargo fmt   --manifest-path Cargo.toml --check
cargo clippy --locked --manifest-path Cargo.toml --all-targets -- -D warnings
cargo deny  --manifest-path Cargo.toml check
```

Only `Cargo.lock` regeneration (`cargo generate-lockfile`, `cargo update -w`) runs without `--locked`.

### Zig

The terminal's engine (`ghostty-vt-sys`, libghostty-vt) is built from pinned sources with **Zig 0.17.x**, a build tool
only: nothing Zig is shipped, installed or fetched by a build script. The build uses a `zig` 0.17.x on PATH (or `ZIG`).
The Rust job's image gets its Zig from mise (`zig` in `test/container/mise.toml`, locked in `mise.lock`; bump it there
and run `mise lock`, [CI](ci.md#the-rust-toolchain)). The other CI hosts (the macOS runner, the Ubuntu jobs) get it
from `test/container/zig.sh`: bump `ZIG_VERSION` and the sha256 lines there from `https://ziglang.org/download/index.json`,
and keep both at the same version.

### Platforms

Linux and macOS are supported; Android is not a target, but the door stays open. Every `cfg(target_os)` gate names its
Android stance. Rust's Android target is `target_os = "android"`, not `"linux"`, so a Linux-kernel fact (`/proc`,
`SO_PEERCRED`, inotify) is gated `any(target_os = "linux", target_os = "android")`, and a desktop-distro fact (systemd,
bwrap) `target_os = "linux"` alone with the Android stance (a stub, or "unsupported") in a comment. Every `cfg` chain
ends in a fallback that returns `None` or `Unsupported`, never a missing item. Platform code sits in one module or
function per crate. The type-check (`rustup target add aarch64-linux-android` first) is
`cargo check --locked --manifest-path Cargo.toml --target aarch64-linux-android -p runstav -p draugr -p eitri -p gleipnir -p heimdall -p ratatoskr`.
`ratatoskr` depends on `urdr`, whose bundled SQLite is C, and compiling C for Android needs the NDK. A type-check
does not link, so without the NDK stub the C compiler and archiver: `CC_aarch64_linux_android=/usr/bin/true
AR_aarch64_linux_android=/usr/bin/true` (the Rust is still checked in full; only the C object files are fake).

## The hub since phase 7

There is no Lisp runtime. Ratatoskr is the whole server side, and the editor is its client ([hub.md](hub.md)):

- **One process, one writer.** The hub serves every method of the registry itself; no backend process sits behind it
  and nothing is forwarded. It is `work.db`'s only writer ([coordination.md](coordination.md#who-writes-what)), the
  owner of every agent session and the gateway.
- **The login shell's environment** reaches it as `env/set` (`shell_env.rs`): an overlay in the hub's memory that every
  process it starts next takes.
- **The user's git commands** (`stofn/src/git.rs`, `As::User`) do not wait for an editor. `stofn/src/user_env.rs` reads
  `$SHELL -l -i -c` once for each command of the user (no cache): no terminal, a session of its own, killed as a group at
  10 s or on a stop. It takes only the `env -0` output between two marks, with the filter of `env/set`. When the read
  fails, git runs with the hub's environment and a git error says why. Two things that `env/set` keeps out reach the
  user's git: the shell's `SSH_AUTH_SOCK`, and its `GIT_CONFIG_COUNT` group, whole or not at all (git stops every
  command at half a group). What a startup file leaves in the shell's group is killed after the read; an agent that
  detaches itself is not reached. Both commits (`tx commit` with a message, `git/commit`) read the shell before they
  change anything: a shell that did not start or did not answer refuses them, one that ended without its variables lets
  them run and puts a notice in the answer. `tx commit` asks for the editor's unsaved text after that read.
- **The editor's background jobs** (grammars, mermaid, the browser, local AI servers, onboarding installs) are the hub's
  `exec/*` jobs; a server that stays up for days starts with `no_timebox`
  ([hub.md](hub.md#jobs-exec)).
- **At start** the hub reaps the process groups `runtime.db` recorded.
- **The doctor** reads the job sandbox's state from `drgnx doctor --json`.

## runstav: the contract

`crates/runstav` holds what the hub protocol is on the Rust side; the server, the client half and the tests share it.

- **`wire`**: `Request {id?, method, params}` (`params` is `{}` when absent; no `id` makes a notification), `Answer {id,
  result, ignored?}` (`ignored` left out when empty), `ErrorAnswer {id, error}`, `Error {code, message, path?}` and
  `Event {event, data}`. An `Id` is a number or a string. The codes are `no-method`, `not-allowed`, `proto`,
  `invalid-params`, `schema` and `internal`. Not JSON-RPC: no `jsonrpc` key.
- **`line`**: a client line is at most `MAX_CLIENT_LINE` (1 MiB) and `codec()` enforces it (a longer line is an error,
  and the connection is closed); a hub line is at most `MAX_HUB_LINE` (16 MiB). `parse_strict` refuses a duplicate key at
  any depth, nesting deeper than 64 (the top object is depth 1) and anything but an object at the top. Its `LineError`
  carries the path (`params.env[1].k`) and the line's `id` when it can be read: the top-level `id` of a line that is JSON
  (duplicates and depth aside), else the first `"id": <digits>` followed by `,` or `}`, so the
  sender gets an `invalid-params` answer instead of waiting.
- **`jsonrpc`**: the one JSON-RPC 2.0 module for ACP and MCP (not the hub protocol). `parse(line)` gives a `Message`
  (`Request`, `Notification`, `Result`, `Error`); invalid JSON is `-32700`, and a batch (removed in MCP 2025-06-18), a
  duplicate key (through `line::parse_strict`), a wrong `jsonrpc` or any other shape is `-32600`. `Pending<T>` holds
  outstanding client requests by id with deadlines; `resolve` and `expire` each remove an entry, so it ends once.
- **`text`**: the one sanitizer for user-visible text. `CONTROL` is the set of control characters it replaces; `one_line`
  (runs of control characters and `\n\r\t` become one space, cut at N characters with `…`, `header` also drops `]` and
  `#`), `coord_line` (event summaries and card titles as the store keeps them: each control character a
  space, cut at N characters, no `…`), `cut` (the MCP tool-text rule; says whether it cut) and `agent_label` (`ext:KIND:…` is "outside agent
  (unverified) KIND").
- **`url`**: `check(url, schemes)` refuses `NAME::` transports, schemes outside the list (`user@host:path` is `ssh`, an
  absolute path `file`), control characters, a leading `-`, http(s) userinfo and a missing host. `provider_base` is the
  gateway's rule: `https`, or `http` on any host, with `clear_text` set off loopback; no fragment or userinfo.
- **`decode`**: `typed::<T>(&params)` decodes through `serde_path_to_error` around `serde_ignored`. It returns the value
  and the keys `T` has no field for, as paths (`env[0].x`), which become the answer's `ignored`. A value that does not
  fit is `invalid-params` with the path of the part that did not; a field missing at the top has no path.
- **`proof`**: `Cap` is 32 random bytes as 64 lowercase hex, kept in a `secrecy` string (no `Debug`, zeroed on drop);
  `Cap::read` refuses a file over 256 bytes or one that is not exactly 64 lowercase hex. `nonce()` is 16 random bytes as
  32 hex. The client proves `HMAC-SHA256(cap, "drgnx-hub client " + hub_nonce + " " + client_nonce)` and the hub
  `HMAC-SHA256(cap, "drgnx-hub hub " + client_nonce + " " + hub_nonce)`, keyed with the cap's 64 hex characters as ASCII
  `verify` decodes both proofs to 32 bytes (a malformed one, uppercase included, is never
  valid) and compares the bytes in constant time (`subtle`).
- **`paths`**: `data_dir`, `socket_path`, `cap_path` (`hub-HASH.cap`) and `lock_path` (`hub-HASH.sock.lock`).
  `session_dir(env, socket, SID)` is one agent session's directory, `<socket dir>/s/SID/` (design §4.2): it holds
  that session's sockets, `hub.sock` (agent class) today and `mcp.sock`, `search.sock` and `gateway.sock` later; a
  sandbox is given `s/SID` alone (Gleipnir's run parent is `s/`). Over 103 bytes for its longest
  socket (`gateway.sock`) it is `<tmp>/drgnx-hub-UID/s/SID/`; a SID that is not letters, digits, `-` and `_` is
  `PathError::BadName`. `make_session_dir` makes the socket dir (or that `<tmp>` one), `s/` and `s/SID/` with
  `private_dir` and checks each with `trusted_dir`. `private_dir` makes a directory 0700 (parents too) when it is not
  there, refuses one that is a link, not a directory or another user's, and chmods it 0700 through the descriptor it
  checked (opened with `O_NOFOLLOW`).
- **`registry`**, **`methods`**, **`types`**, **`events`**: every method with its classes, typed params and result,
  `writes` flag and doc; the named input types; the event types. The registry in code is the one source: the hub prints
  its JSON and its method table (`drgnx methods --json|--markdown`), and no copy is kept in git. See
  [hub.md, "The registry"](hub.md#the-registry-protocol-v1).

`cargo test -p runstav` runs the unit tests (RFC 4231 case 2 for the HMAC, the socket fixture below), a
compile-fail doc test that `Cap` has no `Debug`, and the proptest `tests/proptest_line.rs`: random byte streams, read in
random pieces, through the codec and `parse_strict` never panic, and the codec never holds more than one line's limit
plus the read that went past it.

## hermod: the ACP client

hermod speaks the Agent Client Protocol to one agent process (Claude Code's or Codex's ACP adapter, `agy acp`).
It is generic (no drgnx type) and sits on `agent-client-protocol-schema` (the types), runstav's `jsonrpc` and `line`
(the codec: lines of at most 1 MiB, a longer one is dropped) and draugr's `spawn` (own process group, bounded stderr
tail). There is no SDK role framework.

- **Tasks.** A connection is one child, a writer task (lines to its stdin), a reader task (lines from its stdout) and
  a watchdog that waits for the child. `Conn::spawn(spec, ConnOpts { deadline, stderr_tail, tap })` returns the `Conn`
  (cheap to clone; dropping every clone closes the child's stdin) and the event receiver, which the owner drains
  (1024 events buffer).
- **The line tap** (`ConnOpts::tap`, a `LineTap`; a recording's, [recordings.md](recordings.md)): `line(Dir, line,
  instant)` for every line, `In` on the writer task before it is written, `Out` on the reader task before it is
  handled, so each direction keeps the wire's order and an answer is never seen before its request; `exit(code,
  signal, stderr)` once, after the last line, with the tail `Exit` carries. `ConnOpts` is `Clone`, no longer `Copy`.
- **Calls.** `initialize` (always without the `terminal` capability; `terminal/*` requests from an agent get -32601),
  `new_session`, `load_session`, `resume_session`, `close_session`, `set_mode`, `prompt`, `cancel`, `fork_into`. Every
  call except `prompt` has the connection's `deadline`: a missed one fails that call with `Error::Deadline`, and the
  connection keeps working. A `prompt` ends by the agent's answer, `cancel`, or the child's exit (`Error::Closed`).
  `PromptOutcome` carries the stop reason, the turn's token usage and `_meta.turnId` when the agent sends one.
  `ext_request(method, params, deadline)` sends an extension request (`_drgnx/context/drop` …) and returns the
  agent's result as it is, for the caller to check.
  `reported_mode(sid)` is the mode (`modes.currentModeId`) the answer that opened the session on this connection
  reported (`session/new`, `load`, `resume` or `fork`), or `None` when it reported none: the mode a lock checks,
  never the one it asked for.
- **Fork.** `fork_into(ForkInto { source, cwd, mcp, at, meta })` sends `session/fork` with `{sessionId, cwd,
  mcpServers, _meta}`: the new session gets its tools (without `mcpServers` a forked agent has no drgnx tools) and the
  caller's `_meta` (a lock's options; without them the fork has no lock). With `at: Some(ForkPoint { message_id })`
  the point `_meta.jetbrains.air.fork {version: 1, messageId}` is merged into that `_meta`, key by key; without one, a
  plain fork of the session's end. The source need not be a session this connection opened: a fresh process forks what
  the agent kept on disk, which is how the hub always forks (a new process per fork, so the lock is applied and
  verified at launch).
- **Events.** `Update { at, sid, update, message_id }`: `at` is the receipt time in seconds since the epoch, taken
  when the line is read and never going backwards; `message_id` is the `messageId` of a message or thought chunk.
  `Request(Incoming)`: `Permission`, `ReadFile` or `WriteFile`, each with a `Responder`. A responder dropped
  unanswered answers -32800 "cancelled"; once the child has exited, `respond` fails with `Error::Closed` and
  `is_cancelled()` is true. `Exit { code, signal, stderr }` comes exactly once, after every update the child wrote
  (the reader gets two seconds to drain), with the last `stderr_tail` characters of stderr; calls still waiting fail
  with `Error::Closed`.
- A notification or a request outside the schema whose method starts with `_` (an agent's extension) comes as
  `Event::Ext { method, params }` or `Incoming::Ext { method, params, resp }`, its params unchecked: the owner checks
  and answers them (the hub: `docs/develop/hub.md`, "The _drgnx/panel extension"). Other unknown notifications are
  ignored; other unknown requests get -32601.
- **ACP v2** (a draft; `agent-client-protocol-schema` 1.19.0 with `unstable_protocol_v2`). `ConnOpts::v2` makes
  `initialize` ask for `protocolVersion: 2` (`info`, `capabilities`, the panel's `_meta`); an agent that answers 1 gets
  the v1 path on the same connection, silently. `AgentInfo::proto` and `Conn::proto()` say which (`Proto::V1|V2`); the
  v2 `capabilities` are given to the hub in the v1 shape it keys on (a v2 agent resumes and loads through
  `session/resume`). hermod translates v2 into the events the hub already consumes (`src/v2.rs`; updates are read as
  JSON, so a draft revision adds no schema dependency):
  - **The turn.** `session/prompt` resolves at insertion; the turn's end (`prompt()`'s answer) is the first
    `state_update idle` after a prompt the agent has acknowledged, with its `stopReason`, `usage` and `_meta.turnId`
    (`error` with its `error` object: `Error::Rpc`). A repeated `idle` (the background list changed) ends nothing; an
    `idle` that came before the answer is kept for it; the answer `-32800` (dropped before insertion) is a cancelled
    outcome, not an error; the agent's exit ends every waiting turn with `Error::Closed`. Every acknowledged prompt
    ends with the one `idle` (the first carries the usage, so it is counted once).
  - **Events.** `Replace` (a whole-message upsert: `user_message`, `agent_message`, `agent_thought`), `State` (the
    foreground state, `Unknown` kept as unknown, and `background`: `None` when the agent omits it, `Some(vec![])` for
    `[]`, an unknown type as `BackgroundRef::Other`), `Terminal` (`terminal_update`, and `terminal_output_chunk` with
    its base64 decoded per chunk), `Subagent` (the raw `subagent_update`). The kinds that have a v1 twin arrive as
    `Update`: `tool_call_update` (the first sight of an id is a v1 `tool_call`; `paused` is `in_progress` and
    `cancelled` is `failed` in the v1 status, the real status and `capabilities.cancel` ride in
    `_meta["_hermod/status"]` and `_meta["_hermod/can_cancel"]`; a v2 `diff` item, which is structured `changes` plus
    git patch text, becomes the v1 diff items the hub reads: one `{path, oldText, newText}` per hunk of the patch for each
    file of `changes` (the hunk's context kept in both texts, as Codex's one diff per hunk; an added file has no
    `oldText`, a deleted one an empty `newText`), and a file with no usable patch text — none, a format other than
    `git_patch`, a move or a copy — is named with empty texts), `tool_call_content_chunk`, `plan_update` (as the v1 plan), `usage_update`, `available_commands_update`,
    `notice`, `config_option_update` (`configId` is `id`).
  - **Requests.** `cancel_tool_call`, `cancel_terminal` (`tool_call/cancel`, `terminal/cancel`) and `cancel_child`
    (`session/cancel` with the child's id); on v1 each returns `Error::Rpc { code: -32601 }` without writing. On v2
    `load_session` sends `session/resume` with `replayFrom: {type: "start"}`, `resume_session` the same without it,
    `set_mode` and `set_model` are `session/set_config_option` (the mode option the agent reported; none: -32601),
    `authenticate` is `auth/login`, and an MCP server config carries its `type`.
  A v2 `session/request_permission` (`title`, `description`, `subject`, no `toolCall`) reaches the hub as the v1 request
  it decodes: the `toolCall` is the subject's tool call (`type: tool_call`, applied first as a `tool_call_update`, so the
  call exists before the prompt), or for `type: command` an `execute` call with `rawInput {command, cwd}` (its
  `toolCallId` when it has one), else a call of the request's own id with the request's `title`; the answer is the same
  `outcome` object in both versions.
  **Falling back.** An agent that answers the v2 `initialize` with `protocolVersion: 1` is spoken to in v1. One that
  answers it with an error is still there: `initialize` asks again as v1 on the same connection, once (a second error is
  the answer), and `AgentInfo::v2_fallback` carries the first error's message. One that exits at the ask ends the
  connection (`Error::Closed`): the owner starts the agent again as v1 (the hub: once, `launch`), and no further. The hub
  tells which in `Snapshot.proto` (`v1`/`v2`) and `Snapshot.v2_fallback` (`rejected: …`, `exited: …`).
  Not translated: session messages, compaction, `replay_complete`.
- **Tests.** `crates/hub/hermod/tests/v2.rs` runs scripted v2 children (negotiation, the turn, upserts, background
  lists, the cancel requests); `crates/hub/hermod/tests/conn.rs` runs scripted `/bin/sh` children, and for a fork the mock agent
  `ratatoskr-mock acp --state DIR` (`RATATOSKR_MOCK`, else beside the test binary, built there when missing): two
  processes on one state folder show a fork on a connection that never saw the session.

## eitri: no-link file access

`crates/eitri` is how the runtime touches a path someone else can change (an agent's tree, a candidate program):
every open refuses a link in any component and hands back the fd it checked, so what was checked is what is used.
It names no drgnx type or path. Every error is an `FsError`: `Link { path }`, `NotRegular`, `NotDir`, `TooLarge {
cap }`, `Escapes`, `Untrusted { path, why }`, `Unsupported` or `Io`.

- **`open_path(abs, kind)`** and **`open_beneath(dir, rel, kind)`** return a `Pinned { fd, dev, ino, is_dir }`.
  `kind` is `Dir`, `File` (a regular file) or `Any`, checked with `fstat` on the fd. Linux and Android use
  `openat2(O_PATH | O_CLOEXEC, RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS)`, plus `RESOLVE_BENEATH` for
  `open_beneath`; macOS uses `open`/`openat` with `O_NOFOLLOW_ANY | O_NONBLOCK | O_NOCTTY`. A `rel` that is absolute
  or has a `..` component is `Escapes` before any syscall. A kernel without `openat2` (before 5.6, or one that
  refuses its flags) gives `Unsupported`: there is no fallback that resolves by path. Any other OS is `Unsupported`.
- **`read_regular(dir, rel, cap)`** pins the file with `O_PATH` and the same resolution (that opens nothing: a FIFO,
  a socket or a device node is refused as `NotRegular` before any open side effect), then, a regular file only,
  opens that same inode `O_RDONLY | O_NONBLOCK | O_NOCTTY` through `/proc/self/fd/N`; without `/proc`, and on macOS,
  it opens directly and refuses after the open. It reads at most `cap + 1` bytes; one more than `cap` is `TooLarge`.
- **`write_regular(dir, rel, bytes, mode)`** opens the parent with `open_beneath`, creates `.eitri-<16 hex>` in it
  with `O_CREAT | O_EXCL | O_NOFOLLOW` and `mode` (at most 0o777, less the umask), writes, `fsync`s and `renameat`s
  it over `rel`. A link at `rel` is replaced, never followed; anything else that is not a regular file is
  `NotRegular`. The temporary file is removed on every error. After the rename the parent directory is `fsync`ed
  (opened again through the held fd, which may be `O_PATH`), so a crash cannot lose it. Between the kind check and
  the rename a target swapped for a FIFO or a socket is replaced by the new file, a directory fails with `EISDIR`:
  accepted, since the rename never writes through anything and the agent could delete that entry anyway.
- **`remove_beneath(dir, rel)`** opens the parent with `open_beneath` (a link in any component before the leaf is
  refused) and `unlinkat`s the leaf at the parent's held fd: a leaf that is a link goes as a link, and what it names
  is never touched. A leaf already gone is done; a directory is `NotRegular`.
- **`symlink_beneath(dir, rel, target)`** opens the parent the same way, makes the link at `.eitri-<16 hex>` with
  `symlinkat` (the target copied as bytes, never resolved; empty or with a NUL byte refused) and `renameat`s it over
  `rel`: an old leaf that is a link or a regular file is replaced, never followed. The same on Linux and macOS (no
  `openat2` branch).
- **`trusted_program(candidates)`** returns the first candidate that only root can change, as a `TrustedProgram {
  path, dev, ino }`: an absolute path with no `.` or `..`, opened with `open_path`, a regular file with an execute
  bit, owned by uid 0 and not group- or world-writable, in directories up to `/` that are owned by uid 0 and not
  group- or world-writable (so never under `/tmp`). Otherwise the last candidate's `Untrusted { path, why }`.
  POSIX ACLs need no check of their own: an ACL entry that grants write raises the ACL mask, and the mask is the
  file's group bits in `st_mode`, so the group-writable test sees it (a test sets a real ACL and shows the refusal).
  File capabilities are not examined: only root (`CAP_SETFCAP`) can set them, and root is who the program trusts.
  `root_only_file(path)` is the same check without the execute bit, for data bound into a sandbox by path (the
  resolver's file under `/run`). `system_owned_file(path, max_uid)` widens the owners to uids of at most `max_uid` (a system
  account's), and `pin_system_owned_file` returns the fd it checked, so the caller binds the fd and not the path again.
  Callers pass fixed candidates (bwrap, `sandbox-exec`, git); `PATH` is never searched. A link in any component,
  the last one included, is refused even when root owns it: the candidates are the distributions' own regular files.
  Not every system program is one (Ubuntu 26.04's `coreutils-from-uutils` makes `/usr/bin/env` a link into
  `/usr/lib/cargo/bin/coreutils/`), so the tests that need a trusted program take `/usr/bin/env`'s resolved path.

**True names of the hub's own roots.** A link above a folder the hub owns is the system's (macOS's `/etc`, `/var` and
`/tmp` are links into `/private`; a home moved behind a link), so those roots are taken by their true name once and
everything below them is then checked with no link followed: the hub's state folder at start, the plugins folder at
install, a fork's system read roots (`/usr`, `/etc`, `/opt`), and a project's git common folder, which names its
history (git writes a linked worktree's `gitdir:` resolved, so the main tree and its worktrees are one project).
Links inside an agent's tree or a plugin's source stay refused. The explorer's watcher may report a watched folder
by its true name (macOS's FSEvents), so a reported path is put back under the folder's listed name. On macOS the
runners' ssh socket folder goes under `/tmp` when `$TMPDIR` (`/var/folders/…/T/`) is too long for a socket path.
`TMPDIR` set to a folder behind a link reproduces the class on Linux. A test that puts its files under `TMPDIR` meets the
same rule: on a Mac, run the tests with the folder's true name, `TMPDIR="$(cd "$TMPDIR" && pwd -P)"`, or the file steps
refuse the link `/var`.

`cargo test -p eitri` runs the unit tests (links in every component, `..` refused with no syscall made, a FIFO
refused within 100 ms, the cap, a write over a link, no temporary file left, `ENOSYS`/`EINVAL` from `openat2`
injected through a test seam, each `Untrusted.why`) and the proptest `tests/tree.rs`: random trees with links to
inside, outside and `/`, where every `Ok` is the `(dev, ino)` an `lstat` walk finds and every path through a link is
`Link`. The fixtures that need root-owned ancestors (`/var/lib/glp-…`) run as uid 0, as in the build container, and
are skipped otherwise.

## draugr: passed fds and git

`crates/draugr` starts and ends Ratatoskr's processes ([hub.md](hub.md#ratatoskrs-children-draugr)). For the sandbox it also
passes descriptors at fixed numbers, forks sandboxes from one pinned thread, and runs git.

**Passed descriptors.** `spawn::Spec` has `pass_fds: Vec<PassFd>`, each `PassFd { fd: Arc<OwnedFd>, target }`. The
child gets exactly 0–2 and the targets, in this order:

On Linux a start is `posix_spawn` called by draugr (`native.rs`), with no fork of the hub and no code of ours in the
child. Steps 1 and 3 become file actions: the targets are checked and every source (the pass-fds and the stdio sources)
is copied close-on-exec to a number above the highest target; the child gets `adddup2(copy, target)` for each (the `dup2`
clears close-on-exec on the target, in the child only) and then `addclosefrom_np(highest target + 1)` and an `addclose`
for each descriptor from 3 to the highest target that is open without close-on-exec and is no target, so nothing else
reaches the program, also a descriptor the hub inherited without close-on-exec. The parent never holds a descriptor
without close-on-exec. A failed exec is the error of `posix_spawn`, so there is no report socket and no filler (step 2).
Steps 2 and 3 below are the forking start (`Opts::deny_syscall`, other systems, Linux on musl).

1. The targets are checked: each 3 or more, each once (else `InvalidInput`). In the parent, every source is copied
   with `fcntl(F_DUPFD_CLOEXEC, highest target + 1)`, so no `dup2` in the child overwrites a source it still needs.
2. Every free number from 3 to the highest target is held with a close-on-exec copy until the child is started.
   std reports a failed exec over a socket it opens just before the fork, at the lowest free number; on a target
   the child's `dup2` would close it, and a failed exec would look like a start. Another thread that closes a low
   descriptor during the spawn can free a number for it. So the parent records, for each target, the file open on
   that number (`Moved::expect`), and the child checks that no target holds another file before any `dup2`; if one
   does it stops with `EBUSY` through std's intact report socket and the parent holds the numbers anew and spawns
   again (four tries). The test `a_failed_exec_is_reported_when_a_held_number_was_closed` closes every held number
   and shows the guard fire and the exec failure reported as it is. (The clobber itself could not be reproduced on
   this toolchain, so this is a guard, not a measured fix.)
3. In the child (`pre_exec`, no allocation): every descriptor from 3 up is marked close-on-exec, with
   `close_range(3, ~0, CLOSE_RANGE_CLOEXEC)` on Linux and Android. Before Linux 5.11, and on macOS, an
   `fcntl(F_SETFD, FD_CLOEXEC)` loop up to `RLIMIT_NOFILE` (at most 2^20) does it. Then each source is `dup2`'d to
   its target, and `dup2` clears close-on-exec on the copy. So a descriptor the hub inherited without close-on-exec
   (from systemd, launchd or Emacs) reaches no child. This holds for every spawn, not only those with `pass_fds`.

`spawn` consumes its `Spec` and drops the `PassFd`s once the child is started, so the parent keeps no copy of a pipe
end it waits on for EOF. Never keep a clone of a `Spec` that has `pass_fds`.

**The spawner thread.** bwrap's `--die-with-parent` and the reduced helper's `PR_SET_PDEATHSIG` fire when the
*thread* that started them exits. A spawn from a tokio blocking-pool thread killed the sandbox when that thread
retired, 10 s later. So every start (`spawn`, `spawn_with`, `spawn_pinned`, `spawn_now`, `spawn_direct`) hands the
spec to one thread, `draugr-spawner`, which is started on first use and lives as long as the process. That thread
enters the caller's runtime and spawns. If the caller stopped waiting, the thread kills the child's group.
`spawn_pinned` is the older name of the same start. A spawn with `Opts::nice` goes to the
kept spawner thread of that niceness (`draugr-nice<N>`, which sets its own niceness first): on Linux a child has the
niceness of the thread that creates it, so there is no instant at which it runs at the hub's. The wait on a spawner
thread's queue has a deadline (`START_DEADLINE`) like every wait of a start.

**`new_session`.** A `Spec` with `new_session` starts its child with `setsid()` before exec instead of a process
group of its own (std's `setpgid` runs before `pre_exec`, and a group leader cannot `setsid`). Gleipnir's reduced
tier needs it: its helper starts a session itself (GL-T8-1). Either way the child's pid is its group's, so
`kill_group` ends it.

**git.**
- `git::git_program()` gives git from a root-owned path (`eitri::trusted_program`), never through `PATH`.
  - Linux: `/usr/bin/git`.
  - macOS: never the `/usr/bin/git` shim, which runs whatever developer dir is selected. It reads the link
    `/private/var/db/xcode_select_link`. That link and every directory up to `/` must be root's and not group- or
    world-writable. The program is then `<developer dir>/usr/bin/git`, which must pass `trusted_program`. The
    Command Line Tools pass; Xcode under the admin-writable `/Applications` is refused.
  - Any other OS (Android included): `Unsupported`.
- `git::command(&GitCall { place, allow_protocols, args })` returns the argv after the program, and the environment
  to add.
  - **The argv.** Every call starts with `-c core.fsmonitor=false -c core.hooksPath=/dev/null -c core.pager=cat -c
    core.editor=false -c protocol.ext.allow=never`. `Place::Trusted { read_only: true }` adds
    `--no-optional-locks`. Then come `args`.
  - **The environment.** Every call gets `GIT_TERMINAL_PROMPT=0` and `GIT_ALLOW_PROTOCOL` (the protocols joined by
    `:`; `ext` is refused, since that variable overrides `protocol.ext.allow`). `Place::InSandbox` adds
    `GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_ATTR_NOSYSTEM=1 HOME=/nonexistent
    GIT_LFS_SKIP_SMUDGE=1`. It never sets `DEVELOPER_DIR`, `TOOLCHAINS` or `SDKROOT`, and the caller's part of the
    environment must not either.
  - **Refused anywhere in `args`**, also as `--NAME=VALUE` and as any abbreviation git accepts (a prefix of the name,
    so `--text` too: use `-a`):
    - config: `-c`, `--config`, `--config-env`;
    - programs: `--textconv`, `--ext-diff`, `--extcmd`, `--upload-pack`, `--receive-pack`, `--exec`, `--exec-path`,
      `-O`, `--open-files-in-pager`;
    - files: `--output`, `--template`;
    - repository location: `--git-dir`, `--work-tree`, `-C` (they would bypass `check_trusted_repo`).
    A short letter is refused alone, with a value attached (`-Ovim`) or in a cluster (`-iO`).
  - **Refused after a subcommand:** `-u` after `clone`, `fetch`, `pull`, `ls-remote` or `archive`; `-x` after
    `rebase` or `difftool`.
  - **The subcommand is on a list** (`SUBCOMMANDS`): the first argument that does not start with `-` must be a listed
    git builtin, and a call with none is refused. An unknown name would run an alias from the repository's config or
    a `git-NAME` program from git's exec path or `PATH`; `submodule`, `bisect`, `hook`, `filter-branch`,
    `maintenance`, `difftool`, `mergetool`, `config`, `help` and `daemon` are not listed. The option deny-list above
    stays as it is (an allowlist of options per subcommand was judged not worth its breakage: the deny-list is the
    stricter side for every option that names a program, a file or a repository).
  - **The rule for callers:** values that came from an agent go after `--`, or are checked as hex object ids.
- `git::check_trusted_repo(repo, in_ledger)` refuses `InLedger { path }` when any of these lies in a folder for which
  `in_ledger` is true (it is asked about the path and every folder above it):
  - the git dir: `repo/.git` as a directory, or what a `.git` file's `gitdir:` line names (read with `read_regular`,
    at most 4 KiB, relative to `repo`);
  - the common dir: what `<git dir>/commondir` names, or the git dir;
  - `config` and `config.worktree` in both, and every `<common dir>/worktrees/*/config.worktree`.
  Every path is opened without links, and a link anywhere is refused, since git would follow it. `..` is resolved by
  components, which is safe because no link was followed. A `gitdir:` line that looks like a remote
  (`/ssh:host:/x`) is just a missing path. Phase 6 passes the ledger.
  **What it does not hold (gate review S9, DEFERRED):** the check reads paths once, and git later opens them by path
  again, so an agent that can write the worktree could swap `.git` (a directory or a `gitdir:` file) in between. The
  repository's own config can still name programs the overrides above do not cover (`filter.*.clean`/`smudge`/
  `process`, `diff.*.command` and `textconv`, `diff.external`, `core.sshCommand`, `credential.helper`,
  `core.askPass`), and `status` and `diff` read each populated submodule's own config. So phase 6 must keep `.git`
  pinned (not writable by any agent) while agents run, and pick its trusted subcommands with this in mind; blanking
  those keys here would also drop the user's own global helpers for a trusted fetch.

`cargo test -p draugr` covers this:
- `spawn::tests`: three pipes at 3, 4 and 5, and at the sources' own numbers rotated; a parent fd without
  close-on-exec that the child never sees (the child lists its descriptors through `/dev/fd`); the passed fds
  dropped after the spawn; bad targets; a `setpriv --pdeathsig KILL` child that `spawn_pinned` started from a
  blocking-pool thread, alive 1.2 s after that thread retired.
- `tests/fds.rs`: a failed exec with targets 3–63 is still an error. It is its own test binary, so no other test
  frees a number during the spawn.
- `git::tests`: the argv, the environment, and a table of every refused form with controls. The macOS resolver also
  runs against a fixture under `/var/lib/glp-…`, as uid 0.
- `tests/git.rs`:
  - a planted `core.fsmonitor` and `post-checkout` hook run under plain git, the control, and never through
    `command`;
  - a `.git` file, a `.git` directory and a `commondir` into a ledger folder are refused;
  - a real `git worktree` passes, and is refused when its main repository is in the ledger;
  - links in the metadata are refused;
  - a remote-looking `gitdir:` is not found.

## minni: other CLIs' session files

`crates/minni` reads the session files of Claude Code (`projects/<cwd>/<id>.jsonl`) and Codex
(`sessions/YYYY/MM/DD/rollout-*.jsonl`) into the hub's transcript entries (`user`, `agent`, `thought`, `tool`,
`notice`) and a `Meta` (id, cwd, title, branch, dates, turns). Pure parsing, no I/O: `Reader::feed(bytes)` takes what
was appended and keeps a partial last line for the next feed (`offset()` is what was consumed), so the hub reads a
growing file on from where it stopped. Unknown line types are counted (`skipped()`; `lines()` and `unknown()` give the drift share, `known_skipped` lists the types ignored on purpose), never an error: the formats
change between the CLIs' versions. The tests' fixtures are hand-written, with no real session's content.

## mimir: the MCP server

`crates/mimir` is a tools-only MCP server, hand-written on runstav's `jsonrpc` (library evaluation §12: rmcp is a
dev-dependency for the interop test only). It names no drgnx type: `norn` gives it the coordination tools, and
Ratatoskr gives it a connection.

- **`serve(ctx, tools, info, r, w, limits) -> End`** serves one connection: newline-delimited JSON-RPC 2.0, one
  message per line. A line over `limits.max_in` (1 MiB) ends the connection (`End::LineTooLong`); an answer over
  `limits.max_out` (16 MiB) becomes `-32603`. A `\r` before the newline is dropped and blank lines are skipped. One
  worker answers the lines in order, one at a time, and is the only writer, so answers keep request order. Every line
  read before the end is answered. `End` is `ClientClosed`, `LineTooLong` or `Io(kind)`. `ServerInfo` defaults to
  `{name: "drgnx", version: CRATE_VERSION}`; the name stays `drgnx`, so tool names (`mcp__drgnx__…`) and permission
  rules do not change.
- **Two protocol eras** (`version`):
  - **`initialize`** (2024-11-05, 2025-03-26, 2025-06-18, 2025-11-25): `negotiate` echoes the client's version when
    it is one of these, else answers `2025-11-25`. The answer is `{protocolVersion, capabilities: {tools:
    {listChanged: false}}, serverInfo}`; `serve_dynamic` (a `Provider` that makes the tools at each request)
    answers `listChanged: true`, takes a change between two answers, never during one, and sends
    `notifications/tools/list_changed` once the client has been answered anything and its list is another than the one
    it saw: after a change the provider announces, and after a call that changed it (`tools op=load`). The provider also
    refuses a call before any tool sees it (`Provider::refuse`): a tool error with its code, never `-32602` for a name
    the table knows. Before `initialize`, a request other than `initialize`, `ping` or
    `server/discover` is `-32600` "initialize first": an error, never silence, since a client's discovery probe falls
    back only after an error or a timeout.
  - **Stateless 2026-07-28**: a request whose `params._meta["io.modelcontextprotocol/protocolVersion"]` is set is
    served on its own, with no handshake, unless `initialize` already chose the old era for the connection (the
    `_meta` check comes first). Another version is `-32022` with `data: {supported: ["2026-07-28", "2025-11-25"],
    requested}`, and a missing `io.modelcontextprotocol/clientCapabilities` is `-32602`. `server/discover` answers
    `supportedVersions: ["2026-07-28"]`, `capabilities: {tools: {}}`, the server's name and version in
    `_meta["io.modelcontextprotocol/serverInfo"]`, `ttlMs: 3600000` and `cacheScope: "public"`; `tools/list` carries
    the same `ttlMs` and `cacheScope`, and every result carries `resultType: "complete"`.
- **`tools/list`** gives `{name, description, inputSchema, outputSchema?}` in name order, the same every time.
- **`tools/call`** follows MCP 2025-11-25 (design §4.6 item 7, contract Task 10 as amended):
  - params that are not a CallToolRequest (`name` a string, `arguments` an object or absent) and an unknown tool
    (`Unknown tool: NAME`) are `-32602`;
  - arguments that fail the tool's `check` are a result, `{content: [{type: "text", text: "PATH: what is wrong"}],
    isError: true, _meta: {"dev.drgnx/error": {code: "invalid-arguments", path: PATH}}}`, and the tool never runs;
  - `ToolResult::Err(Fail)` is `{content: [text], isError: true, _meta: {"dev.drgnx/error": {code, path, message}}}`
    (`path` only when the error is about an argument); `Ok` is `{content: [text]}`, with
    `structuredContent` only when the tool declares an `outputSchema`;
  - a tool runs on its own task, so a panic is `-32603` (logged) and the connection goes on;
  - in a `test-hooks` build, `DRGNX_TEST_DIE_AT=mcp-call` makes the hub exit (code 9) when a call arrives, before
    the tool runs (`mimir::die_at`, which einherjar's die points use too), so a bridge row stops the hub in a call
    without timing it.
  Otherwise an unknown method is `-32601`, a line that is not JSON (or not UTF-8) `-32700` with `id: null`, a batch or
  any other invalid request `-32600` (on the request's `id` when it can be read), and notifications, results and
  errors from the client get no answer.
- **Tools** (`tool`) implement `Tool<Ctx>`: `name` (1–128 characters of `A-Za-z0-9_-.`, `valid_name`),
  `description`, `input_schema`, `output_schema`, `check` and `call`. `typed::<Args>()` is a tool's typed arguments:
  `.schema()` is the `inputSchema` (schemars, JSON Schema 2020-12, every object closed with `additionalProperties:
  false`, the top's `$schema` and `title` left out; no arguments is `{"type": "object", "additionalProperties":
  false}`), `.check(args)` is what `check` returns, and `.decode(args)` is what `call` starts with. The decode is
  runstav's `decode::typed` with unknown keys refused: an `ArgsError { path, message }` is `PATH: unknown key`,
  `PATH: required, missing`, or serde's message at its path (`items[2].name`; `arguments` for the whole). The default
  `check` accepts anything, so a tool with arguments overrides it.
- **The bridge** (`bridge`, [hub.md](hub.md#the-mcp-bridge)): `run(connector, stdin, stdout, opts) -> BridgeEnd`
  copies an agent's stdio to a hub socket and outlives the hub. A `Connector` dials (`connect`) and says what comes
  before MCP (`prelude`: an outside bridge's `hello` and `mcp/attach`); a dial fails with `Dial::Again` (dial again
  after the backoff) or `Dial::Fatal` (end). `BridgeOpts` holds the timings (0.1 s doubling to 5 s, give up after
  10 min, a request waits 10 s) and the line limits. `BridgeEnd::code()` is the exit status: 0 when the agent went
  (`StdinClosed`, `StdoutClosed`), 1 for `GaveUp` and `Fatal`.

`cargo test -p mimir` runs `server::tests` (both eras over an in-memory pipe: the handshake, the stateless rules,
every error shape, a bad argument that never reaches the tool, a 1 MiB line that ends the connection, a panicking
tool) and `tests/interop.rs`: rmcp 3.9's client over a Unix socket pair, with `initialize` at each of the four old
versions, `server/discover` at 2026-07-28 and its automatic probe, lists the tools, calls `echo`, and gets a bad
argument back as a tool error with its path and an unknown tool as a protocol error. `bridge::tests` run the bridge
against a real `serve` on a paused clock: the replayed `initialize` whose answer is dropped, a call in flight at the
drop (a tool error, never resent), a call while away (the tool error after 10 s, or the answer when the hub is back
first), `tools/list` from the cache, `list_changed` after a reconnect to other tools, the backoff and the give-up,
stdin's end, and a line over the limit.

## bifrost: the gateway

`crates/bifrost` is the gateway's library: what an agent's or the editor's request must show to be forwarded, and
what reaches the provider. It names no drgnx path: provider ids, URLs, listener ids and the token registry come from
the caller. The changes of the Ratatoskr phase-3 plan are in it (chunked request bodies, keep-alive, a drained refusal, a header-read timeout).

**The caller's types** (crate root):
- `Provider { id, kind, base, auth, messages, caps, price }`. `kind` is `Openai`, `Ollama`, `Llamacpp`, `Tei` or
  `Anthropic`; `base` is a URL already checked by `runstav::url::provider_base`; `auth` is `Bearer`, `XApiKey` or
  `None` (a keyless local server: no key is needed or sent); `messages` says whether it speaks Anthropic's Messages
  API; `price` is `budget::Price`.
- `Registration { class, job, task, agent, chain, budget, openrouter, listener }`. `class` is `Agent` or `Editor`;
  `chain` is the agent's `Step { provider, model }` list; `listener` is `Loopback` or `Session(SID)`, the only
  listener the token is good on. `Registration::editor()` is the editor's: agent `editor`, no job, chain, budget or
  restrictions, on `Loopback`.
- `Restrictions` (OpenRouter's `only`, `ignore`, data collection denied, `zdr`): `Restrictions::new` refuses a slug
  that is not `^[A-Za-z0-9][A-Za-z0-9._/-]*$`.
- `keys::Keys`: provider id → `secrecy::SecretString`, memory only, with no `Debug`, `Clone` or `Serialize`. A key
  is exposed in one place: the upstream request's auth header, which is marked sensitive.

**Admission** (`admit::head`) runs on the request head alone, so a bad token is answered before any body is read:
1. on the loopback listener, exactly one `Host`, `127.0.0.1:PORT` or `localhost:PORT` (else 400 "this gateway
   answers on 127.0.0.1 only": the DNS-rebinding class);
2. the token, from `Authorization: Bearer` ("Bearer" as written), else `x-api-key`, looked up by the SHA-256 hex of
   its bytes (`admit::token_hash`) through the caller's `Registry`; a token issued for another listener is no token
   (401 "not a drgnx gateway token");
3. the path, by the registration's class (404):
   - an agent's: `^/v1/(messages(/count_tokens)?|models(/[A-Za-z0-9._:-]+)?)(\?[^#]*)?$` (Anthropic's Messages
     wire) or exactly `/v1/responses` (OpenAI's Responses wire, Codex's; POST only, another method 405), routed along
     its chain (`Route::Chain(Wire)`); a Responses request goes only to the steps whose provider has `wires.responses`
     (none: 400), a Messages one to those with `wires.messages`;
   - the editor's: `/p/PROVIDER/REST[?query]`, PROVIDER in the provider table and REST one of its kind's paths
     (`Kind::paths`: `openai` `/chat/completions`, `/completions`, `/embeddings`; `ollama` `/api/chat`,
     `/api/generate`, `/api/embed`; `llamacpp` `/infill`, `/v1/chat/completions`, `/v1/embeddings`; `tei` `/embed`;
     `anthropic` none), routed to that one provider (`Route::Provider { id, rest }`);
   - either way no `..`, no control, space or `#` character, and only the origin form (`/…`);
4. a `Content-Length` over 32 MiB (`admit::MAX_BODY`) is 413.

A `Refusal { status, kind, message }` answers with the body `{"type":"error","error":{"type":…,"message":…}}`.

**What reaches a provider** (`rewrite`):
- `body`: an agent step's `model` replaces the top-level `"model"`; on OpenRouter's `/v1/messages` and
  `/v1/responses` (any query) the
  registration's restrictions merge into the top-level `"provider"` object, the stricter value winning: `only` the
  intersection (a 400 "no provider in common …" when it is empty, and nothing is sent), `ignore` the union,
  `data_collection` `"deny"`, `zdr` true; every other key of the client's object stays. With restrictions, a body
  that is not a JSON object (or a `provider` that is not one) is a 400; without, the bytes go as they came. Key order
  is kept; a rewritten key the client sent twice is written once, merged from its last value. The editor's route
  never calls it: its body passes unchanged.
- `upstream_uri` (agents): the base without a trailing `/` and then `/v1`, plus the request's path and query;
  `provider_uri` (the editor): the base without a trailing `/`, plus REST, with no `/v1` stripping (OpenRouter's base
  is `…/api/v1`). Both refuse a result whose scheme, host or port differ from the base's.
- `headers`: only `content-type`, `accept`, `anthropic-version` and `anthropic-beta` are forwarded (on a Responses
  request not the two `anthropic-` ones), their control characters removed, plus the provider's auth header with the key (`x-api-key` for `XApiKey`, else Bearer; none for
  a keyless provider). The client's own token never goes upstream.

**Forwarding** (`engine::Gateway`, built with the registry, the provider table and `Keys` behind `RwLock`s, a
`Ledger`, an event channel and one `upstream::Upstream`):
1. admission (above); a refusal answers at once with `Connection: close`, then reads and drops up to 64 KiB of the
   unread body for at most 2 s, so the client is not reset while it still sends (A-25). A client waiting for
   `100 Continue` is not invited to send;
2. an agent whose job has a budget: `Ledger::spent(job) >= budget` is a `GatewayEvent::Budget` and 429
   `budget_exceeded` "the job's budget (N USD) is spent";
3. the body, at most 32 MiB (chunked or not; over is 413);
4. an agent's chain, step by step. A step is skipped, with its reason, when its provider is unknown ("not
   configured"), cannot speak the Messages API ("the gateway cannot carry it") or has no key ("no key", plus
   `GatewayEvent::NeedKeys`, at most once a minute per provider). Otherwise the body is rewritten, sent, and the head
   awaited: no head ("no answer (…)"), or 401, 402, 408, 409, 429 or 5xx while another step remains ("HTTP N"), moves
   on. Each move emits `GatewayEvent::Fallback` when a step remains. The first other head **starts** the answer
   (the chain's literal last step passes its provider's refusal through), and nothing falls back after that. No step
   left: 502 `api_error` "no provider answered: P: WHY; …";
5. the editor's route goes to its one provider with the body as it came: no budget, no rewrite, no fallback. A
   keyed provider without its key is `NeedKeys` and 503 "no key for P in the drgnx hub"; no head is 502;
6. a started answer: the provider's status, `Content-Type` (default `application/json`) and `Retry-After`, then each
   chunk as it comes, through the usage scanner. When it ends, or the client hangs up (which drops the upstream body
   and so its connection), one spend row is recorded through `Ledger::record` (`job` none and agent `editor` on the
   editor's route; status 0 when the client left before the head), then `GatewayEvent::Request`, then `Budget` if the
   job's total reached its budget. A guard's `Drop` writes the row, so it is written once whichever way the request
   ends, and a skipped or abandoned step writes none.

A key is read per attempt and goes only into the upstream request's sensitive header; logs name providers, never keys
or tokens.

**The tap** (`engine::Tap`, `Gateway::set_tap`; a recording's, [recordings.md](recordings.md)): one `begin(Sent)` per
attempt sent upstream (provider, session, the client's path, step N of M, the headers without the sensitive ones, the
body sent and the client's own body when the rewrite changed it, both with every held key replaced by `$SECRET`
through `Keys::scrub`), then `head`, each chunk as read from upstream (key-scrubbed too) and `end`: `Complete` (also a
head the chain moved on from), `Dropped` (no head, or the provider broke off) or `ClientLeft { chunk }`. The exchange is
ended before the upstream body is dropped.

**Listeners** (`listen`): `serve_tcp(gw, listener, port)` for the loopback listener and `serve_unix(gw, listener,
ListenerId::Session(SID))` for a session's socket; the caller binds them. hyper's HTTP/1.1 server with keep-alive
(the token is checked on every request), a 30 s header-read timeout and a 64 KiB head (longer is 431). At most 64
connections on the TCP listener and 8 on a session's socket; one more is accepted, closed at once and logged.

`cargo test -p bifrost` runs `admit::tests` (each refusal and its order, a token of another listener, both path
classes, the proptest `admit_never_panics` over random targets and headers), `rewrite::tests`, `keys::tests` and `tests/engine.rs`: a client over
TCP or a session socket, the gateway on its listener and `ratatoskr-mock llm` as the provider (fallback, the literal
last step, streaming first chunk first, spend once, the budget, a hang-up, need-keys, keep-alive, the drained
refusal, the connection cap, the editor's pass-through, the tap's lines and a hang-up's `client-left`). It finds the mock at `RATATOSKR_MOCK`, else beside its own
binary, so build it first: `cargo build -p domr --bin ratatoskr-mock` (a workspace `cargo test` builds it anyway).

## Every order: skuld

`crates/skuld` is the `orders` test pattern. Code whose
correctness depends on the order of its inputs is split into a **pure core** (no I/O, clock or threads) and a thin
shell that does the I/O; a test runs the core in every order its inputs can arrive in, so an ordering bug fails at
write time instead of flaking later. Crates name `skuld` under `[dev-dependencies]` only.

```rust
#[derive(Clone, Debug)]
enum Ev { Data(u8), Eof, Closed }
skuld::events!(Ev { Data, Eof, Closed });   // the declared kinds: every one must be produced

impl skuld::Core for Conn {
    type Event = Ev;
    fn step(&mut self, ev: Ev) -> Vec<Ev> { /* … */ }   // returns the events its effects raise
}

let mut p = skuld::Partial::new();
let socket = p.source("socket", vec![Ev::Data(1), Ev::Eof]);
let client = p.source("client", vec![Ev::Data(2)]);
p.before((client, 0), (socket, 1));   // a claim the shell keeps; its own test checks it
skuld::every_order(&p, skuld::Bound::default(), Conn::new, |conn, order| conn.check(order));
```

- **The inputs are a partial order:** sources, each in its own order, plus happens-before edges across them
  (`before(a, b)`: event `a.1` of source `a.0` before event `b.1` of source `b.0`). Each edge is a claim about the
  shell; write it next to the test and test it in the shell's tests.
- **Effects re-enter:** the events a step returns are fed back, depth first, before the next external event.
  `check` gets the core and the external order; a failure message also shows everything fed.
- **The bound** (`Bound::default()`): every order while there are at most 20,000 of them (`exhaustive_max`; two
  sources of 8 events give C(16,8) = 12,870). Above that, every order within 2 delays (`delays`) of the natural
  one: the natural scheduler always takes the lowest-numbered source whose next event is enabled, and a delay skips
  the source it would take, once (Emmi, Qadeer and Rakamarić's delay-bounded scheduling). Two chains of 9 events
  have 48,620 orders, so they run the 55 within two delays. `skuld::count(&p, cap)` counts the orders exactly up to
  `cap` (dynamic programming over the sources' positions); the `Report` says how many ran and in which `Mode`.
- **Random orders on top:** `random_orders(&p, seeds, make, check)` runs one order per seed, drawn uniformly from
  every order (not only the bounded ones) by proptest's ChaCha `TestRng`; the same seed gives the same order.
- **No vacuous pass:** a cycle in the edges ("the edges form a cycle"), no events or no seeds ("no order to run"), a
  declared kind that no order produced (external or re-entrant: "the author forgot the EOF" fails), and re-entry
  deeper than `reentry_depth` (64) each panic with the cause. A failing check panics with
  `order I of N (MODE): [events…], fed: […]: MESSAGE`, and a random one names its seed.
- **What a pass means:** the core is right in every order of the declared events within this bound; nothing about
  events the test did not declare, or about the shell beyond its edges.

`skuld::wait_until(what, secs, f)` is the one real-time wait Rust tests may use: it polls `f` every 10 ms and panics
naming `what` after `secs`. The deadline only bounds a failure, so a test never widens it to pass. `wait_until_async` is
the same for a look that awaits. Both count by `stund::Budget`: a look that takes longer than two steps (a command on
another machine, a stalled host) counts as one step, and the wall clock ends the wait at six times `secs`. A test whose
look is slow and that needs a shorter bound measures the time itself, inside the look.

`skuld::while_running(what, &mut task, fut)` is how a test waits beside a spawned call: a panic in a spawned task only
ends the task, so a test waiting for what the call would have done (a card, a watch, a channel whose sender it also
holds) would wait forever. It returns `fut`'s output, and fails naming `what` and the task's panic when the task ends
first (`abilities/tests.rs`'s ask rows wait for their card this way).

`cargo test -p skuld` checks the helper against answers known exactly: the closed forms (12,870 for 2×8, 1,680 for
3×3, 63,063,000 for 4×4, binomials up to 7×7, the cap), and brute force over every interleaving for the orders an
exhaustive or a delay-bounded run visits (with and without edges, two and three sources), each once; the re-entry
order, each vacuous run, the printed order, a seed's repeat, and a uniformity check that a per-step coin would fail.

## Real time in tests

Rust test code (a crate's `tests/` files, `tests.rs` files and `#[cfg(test)]` items) never sleeps or reads a clock:
no `tokio::time::sleep`, `std::thread::sleep`, `Instant::now` or `SystemTime::now`. They make a test depend on how
fast the machine is. `cargo test --workspace` runs `skuld`'s `real_time_in_tests::no_real_time_in_test_code`, which
reads the sources (comments and strings blanked) and fails naming `file:line` for each banned call.

What a test does instead:

- **Waits for what it needs:** `skuld::wait_until(what, secs, || Some(value))` (or `wait_until_async` where the look
  awaits) polls until the condition holds; the deadline only bounds a failure. A sleep that "lets it settle" becomes a
  wait on what it waited for.
- **Has no elapsed assertion:** an upper bound on a call that has its own timeout is dropped. A bound that is the
  point (a grace kept, a deadline met, a parse under 50 ms) is its own **timing test**:
  `#[ignore = "timing: …"]`, run alone with `-- --ignored` on a pinned host. It may read the clock; the correctness
  assertions stay in a test that does not.
- **Runs on paused tokio time:** `#[tokio::test(start_paused = true)]` makes `tokio::time::sleep` virtual, and the
  check allows it there. In a file that imports `tokio::time::Instant` and has paused tests, `Instant::now` and the
  sleeps of its helpers read the paused clock too (`std::time::Instant::now` is still banned).
- **Needs a time as a value, not a wait:** `skuld::origin()` is an `Instant` to add durations to (a pure timer core's
  test), `skuld::host_now()` the wall clock for a test that compares a time the OS reports (a process start, a file
  time) with now. A unique name comes from the process id, not from the time.
- **Needs a window in which nothing may happen:** `skuld::window(length, "what may not happen")`. Nothing marks that
  nothing did, so the test can only wait; a window can make a wrong program pass if it is too short, never fail a right
  one. It says what may not happen.

Exempt: `#[ignore = "timing…"]` tests and `tests/timing.rs`, `skuld/src/wait.rs` (where these functions live) and the
hub clock's module (`holl/src/clock*`).

## Files written and then run: hlaup

On Linux, running a file that any process holds open for writing fails with ETXTBSY ("Text file busy"). A child that
another thread forks copies the whole file table, the write descriptor included, and holds it until its own `exec`; so
a script written (or a binary copied) and then run at once fails now and then while other threads fork (every test
binary's other tests do). A rename keeps the same file and does not help. `crates/hlaup` is the one way the runtime does it: `hlaup::write(path, contents)` (mode 0755),
`hlaup::copy(from, to)`, or any writing inside `hlaup::private_fds(|| …)`: a thread of its own with its own
file table (`unshare(CLONE_FILES)`), which no other fork copies. That table starts as a copy, so the thread closes every
descriptor but 0, 1 and 2 first (a pipe another thread closes meanwhile still ends at once); the closure opens what it
uses itself. Elsewhere than Linux the closure runs in place. Where `unshare` is refused (Docker's default seccomp profile answers
EPERM; devcontainers and CI containers run under it) the crate falls back to a process-wide lock instead
(`hlaup::mode()` says which: `private-table`, `lock` or `direct`; `drgnx doctor` prints it as `exe_mode`; `DRGNX_EXE_MODE=lock` forces the lock where `unshare` works, to run a suite as Docker's default profile would): every
write holds it shared while its descriptor is open, and every spawn wrapped in `hlaup::spawn(|| cmd.spawn())` holds
it exclusively from fork to exec, so no such child holds a write descriptor. draugr's spawn, which starts every job, is
wrapped; a raw `Command::spawn` elsewhere is outside the lock, so in lock mode `write` and `copy` also wait, once their own descriptor is closed, until no process holds the file open for writing (`/proc/PID/fd` and `fdinfo`: a fork's copy, until its `exec`), at most 5 s: a file made here is never busy, whoever forked.
The hub uses it for the browser it unpacks and the
`drgnx-key` it copies into a container job's folder, the runner for its job's `drgnx-key` copy, domr for the hub copies
and scripts its scenarios run, the escape harness for its probe's copy, and the tests for every stand-in script they run.

## Virtual clocks: stund

A timer in a crate (a kill's grace, a deadline, a debounce) waits through `stund::sleep` and `stund::timeout`,
not through tokio or `std::thread`. With nothing installed they are tokio's own. A test installs a `Provider`: the hub's
virtual clock (`holl::clock`, moved by `__test_advance`) installs itself with `serve --test-clock`, and with the
`test-hooks` feature `stund::Manual` gives a crate's own test a clock it moves by hand (`advance`, `sleepers`) and
`Manual::scope(future)` runs the code under test on it: only that future's timers read it, so no other test of the process
sees it (a task it spawns is wrapped in `scope` too). A clock that the test moved and that nothing read or waited on panics
at its end: the code under test has another clock. The test waits for the timer
it expects (`skuld::wait_until_async` on `sleepers()`), then advances (draugr's kill grace is the exception for real
processes: `RealSignaller::pause` waits in real time, so a hub on the test clock never parks a kill on a clock that stands
still; a test's own signaller reads the installed clock): nothing in it depends on how fast the machine is. What a
virtual clock cannot do is wait for something outside it (a child's exit, a socket): that is an event wait, with a deadline that
only bounds a failure, and it stays real. A real performance budget lives in the perf lane (`test/timing-rust.txt`, which only
shrinks: `skuld`'s `the_timing_lane_list_only_shrinks`), never in a unit suite. Plan: `docs/plans/drgnx/2026-11-14-virtual-clocks.md` (org folder).

## The conformance harness

`domr` runs **scenarios** (data) against a hub binary: a process that answers the hub protocol on its socket.
Every scenario gets fresh temporary roots under `/tmp/rtsk-XXXXXX/` (`/tmp`, not `$TMPDIR`, so macOS socket paths stay
short; taken by its true name, so `$ROOT` is `/private/tmp/rtsk-XXXXXX` on macOS, where `/tmp` is a link the hub
refuses in a path and resolves in what it reports) holding `home run state data config cache tmp`, and the hub's `HOME`, `XDG_*`, `DRGNX_DATA_DIR`,
`DRGNX_CONFIG_DIR` and `TMPDIR` point there. A hub is started with `--parent-pid` of the harness, so it ends with the
test, and `RATATOSKR_SUPERVISOR=none` keeps a supervisor out of it. Only `PATH` and `DBUS_SESSION_BUS_ADDRESS` are inherited, and
`DRGNX_RATATOSKR_LOG` and `DRGNX_RATATOSKR_STALL_FILE` (the stall watchdog's reports, hub.md) when set. Without it the hub logs `info` with a session's turn stages at `debug` (`HUB_LOG`:
sending, the snapshot before the prompt, the prompt written, each update read and applied) and the long request paths'
stages (target `ratatoskr::stages`, `src/stages.rs`: `history/fork`'s source, step, tree, branch and conversation,
the fork tree's git steps, a session launch's bridge, spawn, initialize and open, a tool call's hooks, call and
after-tool, a debugger tool's gate and work; each line with the ms since the request began), so a failure's log tail
(below) names the stage a session or request stopped at.
`DRGNX_CONFORMANCE_ROOTS=DIR/PREFIX` makes the roots `DIR/PREFIXXXXXXX/` instead. Keep DIR short: the socket path
must stay within 103 bytes.

```
domr --hub-bin PATH --scenarios DIR
     [--only GLOB] [--only-tag TAG] [--require-all] [--perf OUT.json] [--shard K/N] [--timings FILE.json]
     [--rows-at-once N]
domr connect-as --socket PATH
```

- One target, Ratatoskr: every row runs against the one hub binary. There is no Lisp hub and no stand-in backend; a
  row that needs a second process (an agent, a provider, a proxy) starts one of `ratatoskr-mock`'s.
- `--only GLOB` matches the scenario name (`*` and `?`); `--only-tag TAG` the rows that require the tag. A run whose
  filters select no row exits 2 and names the filters, after the summary line: 0 rows prove nothing, and a gate must
  not read such a run as a pass (a wrong group name in `conformance=GROUP/*`).
- `--shard K/N` (1 <= K <= N): of the rows the other filters select, in path order, the Kth of every N, so N runs
  (macOS CI's conformance jobs) split the suite evenly and together run every row once.
- `--timings FILE.json` (with `--shard`): the shards are balanced by the time of each row in FILE, a `--perf` file of an
  earlier run (`cases`, one `name` and `ms` each): the rows go, the longest first, each to the shard with the least
  time so far, and a row with no time weighs the median of the known ones. It is a balance hint and nothing else: a
  missing, unreadable or stale file only changes which shard runs a row, and every row is in exactly one shard for any
  file (no file, or no time for any selected row: the Kth of every N, as before). `test/conformance/timings.json` is
  the repository's hint, and `tooling/drgnx-check.sh` gives it to every shard. Write it again with `domr --perf OUT.json`
  over the whole suite (one file for each shard, or one run with no `--shard`): the `cases` of the files joined are the
  file (`jq -s '{cases: ([.[].cases[]] | sort_by(.name) | map({name, ms: (.ms | round)}))}' domr-perf-*.json > test/conformance/timings.json`); `DOMR_PERF=1` makes the
  script's shards write theirs into the evidence folder that comes back with the logs. The pack's three group shards
  (`conformance-1` to `-3`) are by group name and do not read it.
- `--rows-at-once N` (default 1): N rows run at the same time, each on a thread with a row watchdog of its own. A row
  has its own hub, roots and ports, and it waits most of its time. The rows that require `perf`, `podman` or `sudo` run
  after the others, one at a time: they measure time or use the machine's own state. The result lines come in the order
  in which the rows end. `test/jobs/conformance.sh` gives each shard a twelfth of the machine's
  processors: the unit tests run beside the shards and take longer.
- After the summary line a run prints `domr: shard K/N: R rows, T s` and the 20 slowest rows it ran (`domr: slowest I:
  S s name`), so a shard that is too long names its rows.
- Output: one `PASS name`, `SKIP name (reason)` or `FAIL name: step N (VERB): what` line per scenario, then
  `N passed, N skipped, N failed`. A FAIL of a row that is not `pending` goes on with when each step ran and how long
  it took, and the last 60 lines of each hub's stderr and of its own log, kept before the root is removed: a red that
  does not come again still says where its time went. What each thread of the hub and of each program that it started
  (an agent) waits on comes with it. Exit 0 only with no FAIL. With `--require-all` a SKIP fails too, except `linux` /
  `macos` skips on the other host, `sudo` skips where neither root nor passwordless sudo exists, `perf` rows
  without `--perf`, and rows with a `drop_ptrace` step where the harness has `CAP_SYS_PTRACE` and no `setpriv`.
- `--perf OUT.json` runs the `perf` rows and writes every `measure` step's timings to the file.
- `connect-as` connects to the socket and relays stdin and stdout over it: the other-uid connection runs it as
  uid 65534 (`setpriv` as root where util-linux has it, else `sudo -n -u nobody`; `$SUDO` names the sudo command).
- Started straight under PID 1 (a container's init, `exec`ed by a shell), domr runs as its own child: the harness
  plays an outside agent's bridge, whose identity is its parent process, and the hub refuses an orphan's
  (`mcp/an-outside-bridge-is-ext-and-unverified`).
- Every scenario hub runs on a quiet stand-in machine: `loadavg`, `statvfs` and the power files under `$ROOT/q`, and
  a `test-machine.json` (no pressure, room on disk and in memory) in the hub's exec folder. Without the file the
  hub's admission reads the host's `/proc/pressure`, and a loaded build machine delays a row's job start.

### The scenario format

A scenario is one file, `test/conformance/<group>/<name>.jsonl`. Line 1 is the header

```json
{"scenario": "<group>/<name>", "requires": ["v1"], "doc": "what this row pins"}
```

Every other line is a step `{"do": VERB, ...}`. Steps are numbered from 1 in failure messages.

**The row's bound** (`"bound_s": N` in the header, 120 without it): the steps have the bound without its last 10 s (a
quarter of a bound under 40 s). That one moment ends everything a row does in its steps: a wait ends there in real time,
also when its window does not charge the hub's disk time, and no step and no repeat of a `measure` starts after it. The row
then fails with "the scenario's bound of N s ran out" and what the step says. For a `measure` the failure always has how
many repeats it did and their mean, whether the bound ended a repeat's step or came between two repeats. A `run` with
`retry_ms` and a `poll` that end in a later try say why the try before it was not good. The last part of the bound is for
the failure: the row's `on_failure` is asked and the hub's log is read. Then the run goes on with the next row. A row with a
`within_ms` longer than its steps have is refused when it is loaded. A step that still waits when the whole bound ends (a
wait with no deadline of its own) is caught by the run's watchdog: it prints `FAIL <row>: the row ran past its bound of N s
… in step S (VERB)` and ends the run with exit 1, so no stage guard stops a shard with no row named. The default is
under the shortest window of a stage's progress guard (3 min).

**What a failure shows of the sessions**: each live hub's answer to `agents/list` on a new connection (no answer within
3 s, or half of what is left of the row's bound, is said).

**What a failure asks** (`"on_failure": [{"conn": NAME, "json": REQUEST}, …]` in the header, each request with an
`id`): when a row that is not `pending` fails, after the steps' timing and the hubs' log tails (loro's block
diagnostics left out), each request is sent on its connection (default `c`, captures substituted) and its answer, the
line with its id within 3 s, is added to the failure (6000 characters of it at most). A row whose red comes only on
another machine (the macOS lane) names there what the next run must show; the gate-run rows ask `job/status`,
`exec/list` and `orch/evidence`; `runner/verdict-parsed` asks `status` (the writer's batches and last COMMIT) and
`job/status`, and starts its hub with `DRGNX_RATATOSKR_LOG=info,ratatoskr::runner::propose=debug`, so its log
tail holds `job proposed`: each stage of `job/propose` (plan, pack, id, project, forecast, say, write, after) in
milliseconds of the hub's clock and `commit_ms`, the last batch's COMMIT, beside the write's whole wait. Unit test
`scenario::tests::on_failure_is_requests_with_ids`.

**What a failure keeps of a hub and its services:** first the hubs' threads and log tails, then the row's own
`on_failure` answers. What is left of the row's bound is for the rest, asked of each hub that still lives: for each
service that the hub runs as a process, what its threads wait on (the question takes at most 2 s and half of what is
left); and the hub's dump (`debug stacks`, at most 5 s and half of what is left), which holds what the jobs service says
of its queue. The service writes its own dump after the hub's, so the failure waits for that file too, inside the same
time, and says so when it did not come. The evidence folder keeps the log files and dumps of the hub and of each
service. A connect to a hub ends with the row's wait too, also into a full accept queue. Unit tests
`harness::a_failed_row_*`, `harness::each_ask_for_a_dump_*` and `harness::a_row_whose_hub_takes_no_connection_*`.

**Tags** (`requires`): `v1` (hello v1: every row), `sudo` (euid 0, or `sudo -n true` succeeds), `test-hooks` (the
binary's `version --json` says `"test_hooks": true`), `linux`, `macos`, `perf`, `agent-locks`, `podman` (`podman` is on
the PATH; an excused skip otherwise), `rootless` (`podman info` says the podman is rootless, as the networked container
jobs need; an excused skip otherwise, with the reason), `selinux-user-t` (this login runs in SELinux's confined `user_t`,
the third field of `/proc/self/attr/current`: a `user_u` login; an excused skip otherwise), `real-sandbox` (the binary has **no** test hooks and its `sandbox check --json`
says `ok`; an excused skip otherwise, with the reason: [the real-start rows](#the-real-start-rows)), `chromium` (the hub
gives sessions a browser here: its `sandbox check` reports Landlock ABI 9 or later, and `browser list --json` resolves a
Chromium), `playwright-mcp` (`node` on the PATH and Playwright MCP in `/opt/pw-mcp`, as the browser test image has them),
`internet` (the row reaches the outside network; it runs only with `DRGNX_TEST_INTERNET=1`). `chromium` and
`playwright-mcp` are excused skips where they are missing, except with `DRGNX_TEST_REAL_BROWSER=1` in domr's
environment: real browsers were asked for, so a missing one fails `--require-all`. A tag that is not in this list is a
parse error naming it. A row whose requirement is missing is skipped.

**Known reds** (`"pending": "REASON"` in the header, REASON naming the task that turns it green): the row runs, and a
failure is listed as `PENDING` and counted apart (`N pending` in the summary), never as a failure; a row that passes
while marked fails the run, so the mark goes as soon as its task lands. A row is never deleted for it.

| VERB | Keys | Meaning |
|---|---|---|
| `start` | `hub` (a name, default `hub`), `bin` (`"under-test"` or an absolute path, `$ROOT` being the root: a copy `install_bin` made), `args`, `env`, `same_root_as`, `wait` | start `BIN serve --foreground --parent-pid <harness pid> ARGS` in a fresh root (the `root` step's, or another hub's root); with `wait` (default true) it waits up to 10 s until `ping` answers; `wait: false` is for a start expected to exit |
| `root` | none | make a root with no hub in it (`$ROOT $SOCKET $LOCK …` name its paths). The `run`, `start` and file steps after it work in that root; what `ensure` started there, detached, is stopped when the scenario ends (the lock file's pid, while its start time is the recorded one) |
| `run` | `capture`, `bin`, `args`, `env`, `hub`, `concurrent`, `retry_ms`, `within_ms`, `drop_ptrace`, `expect_code`, `expect_stdout`, `expect_stderr` | run `BIN ARGS` to completion (`within_ms`, default 30 s; a command whose own deadline is longer, such as `recording start` with 60 s, names a window above it) in the hub's root (else the `root` step's): `ensure`, `stop`, `status`, `restart`. `DRGNX_HUB_PARENT_PID` is the harness's, so a hub it starts detached ends with the harness. The root is its podman store too (`XDG_DATA_HOME`): when the scenario ends, passed or failed, every container left there (a fixture a failed row never reached its cleanup step for, a job's) is removed, so none keeps a host port into the next row. `concurrent: N` runs N copies at once, each of which must satisfy the expectations; `retry_ms` repeats the run until they hold. The capture is `{stdout, code, json}`; `expect_stdout` is a string the output contains or a pattern for its JSON (`$capture:NAME` / `$NAME` work in both); `expect_stderr` is a string the error output contains. `drop_ptrace: true` runs it without `CAP_SYS_PTRACE` where the harness has it (bit 19 of `CapEff`: root on a CI host, `--cap-add`), under `setpriv --inh-caps=-sys_ptrace --bounding-set=-sys_ptrace`, since the capability sees through a non-dumpable hub; where `setpriv` is missing the row is skipped with that reason. Podman's default set lacks it, so rows run as they are there |
| `rename`, `remove` | `from`, `to` / `path` | rename-replace a file, remove one (an update of a binary on disk) |
| `install_bin` | `to` | copy the hub under test to `to` (0755), a binary a scenario can replace |
| `connect` | `conn` (default `c`), `hub`, `socket` (`"main"`, `"agent:SID"` or `"path:STRING"`, a captured path with `$NAME` substituted), `as` | open a connection; lines are buffered per connection. `"user"` (default) performs the `hello` macro with a valid proof and consumes the `challenge`. `"service"` and `"raw"` connect and read nothing first (the `challenge`, if the socket sends one, stays buffered; the `mcp.sock` of a session sends none). `"other-uid"` needs `sudo`: it runs `connect-as` as another uid, and makes the root directory 0711 for it |
| `spawn` | `capture`, `argv`, `capture_stdout: {regex, name}` | start a helper (for example `sleep 60`); the capture is its pid, and `NAME_start` its start time. Killed when the scenario ends. `capture_stdout`: the first stdout line that matches within 5 s, its group captured as `name` (a number stays a number). The regex is a small form: literal text and at most one group, `(\d+)`, `([0-9]+)`, `(\w+)`, `(\S+)` or `(.+)`; `\x` in the literals is `x` |
| `http` | `conn` (default `c`), `to` (`"tcp:HOST:PORT"` or `"unix:PATH"`; without it the open connection is used again), `method` (GET), `path`, `headers`, `body` or `body_bytes {fill, n}`, `read` (`"all"` (default), `"head"` or `{bytes: N}`), `close_after` (true: close the connection after the read), `within_ms` (5000) | one HTTP/1.1 request, a `Host` and a `Content-Length` added when missing. `read: "head"` leaves the body unread; `{bytes: N}` reads until N body bytes are in. A server that answers early and closes without reading all of a big body is not an error |
| `expect_http` | `conn`, `status`, `headers` (pattern; names compare lower-case), `body_contains`, `body_json` (pattern; a chunked body is decoded), `within_ms` (5000) | the response read so far must match; more is read until `within_ms` |
| `file_grep` | `paths` (globs: `*` and `?` in a component, `**` for any depth), `absent` | no file matching the globs contains the text (bytes, binary files too: `runtime.db`, logs). Symlinks are skipped; a glob set that matches no file at all is an error |
| `hello` | `conn`, `proof`, `proto`, `expect_class`, `expect_error`, `expect_result`, `capture` | the v1 macro: read the `challenge`, send `hello` with the proof, check the class and, for `valid`, the hub's proof. `proof` is `valid`, `wrong`, `none` or `replay:NAME`. `capture: NAME` keeps the line it sent; `replay:NAME` sends such a line again, as is. `expect_error: CODE` wants the refusal with that code; `expect_result` is a pattern for the reply. A connection is challenged once: a second `hello` on it uses the nonce the first one read |
| `chmod` | `path`, `mode`, `owner` | change a mode (octal string) and/or the owner: `"other"` gives the path to uid and gid 65534, `"self"` back to the harness's (root does it itself; anyone else through passwordless `sudo -n chown`, so such a row needs `sudo`) |
| `send` | `conn`, one of `json`, `raw`, `bytes` | write one line. `raw` is the text as is, plus `\n` unless `"no_newline": true`; `bytes` is `{fill, n, newline}`. In `json`, `{"$repeat": TEXT, "times": N}` is TEXT N times (a long string without a long row). `"eof": true` then closes the sending side (a client that vanished mid-line). `"confirm": true` on a `config/settings` send makes the user's connection allow, with `config/settings-confirm`, every override the hub holds for it (a trust key): the answer then counts them as applied and has no `pending`. A write the hub closed meanwhile is no error: the next `expect_closed` says so |
| `pause` | `conn` | stop reading the connection (what arrives stays in the socket): a client that stopped reading. The next step that reads it reads again |
| `expect` | `conn`, `json` (pattern), `within_ms` (5000), `label` | the first buffered or arriving line that matches; earlier non-matching lines stay buffered. `label` names it as the proof a later quiet step names (below) |
| `expect_next` | as `expect`, `past` (pattern) | the very next line must match. `past` names the lines that can come at any time (a runner link's `ping`): they are taken off the connection, and the first line that is none of them must match |
| `expect_entries` | `conn`, `id` (a session), `contains` (patterns), `within_ms` (5000), `label` | the `agent-entries` events of the session, gathered over as many events as the hub sends, hold an entry for each pattern (an entry is `[index, {…}]`; a pattern names the pair or the object). How many events carry the entries is the hub's timing, so a row never asks one event for two entries. The events of the session are taken off the connection; other lines stay buffered |
| `poll` | `conn`, `json` (a request with an `id`), `expect` (pattern), `within_ms` (5000), `every_ms` (200), `advance_ms`, `label` | send the request and take its reply (by id) again until one matches: for state the hub reaches in the background (sessions resumed after a restart), read back instead of an event that may have gone before the row subscribed. `advance_ms`: the hub runs on its test clock, and between tries the clock moves that much too (`__test_advance`, its answer awaited) |
| `expect_closed` | `conn`, `within_ms`, `silent` | the hub closed the connection; with `"silent": true`, without sending a line first (a refusal answers nothing) |
| `expect_silent` | `conn`, `for_ms` (300), `after` | no line arrives; `after` is required (below) |
| `count_events` | `conn`, `for_ms` (1000), `at_most` (event name → N), `none` (event names), `lacks`, `after` | read the connection for `for_ms` (lines already buffered included) and count its events by name: no name over its `at_most`, none of `none` at all, no line holding the text `lacks`. For traffic budgets; `after` is required (below) |
| `kill` | `hub` or `pid`, `signal` (`TERM KILL STOP CONT INT HUP QUIT USR1 USR2`) | signal the hub (or a captured pid). A `KILL` of a hub ends once the hub has exited (up to 10 s): kill(2) returns before the kernel ends its last thread, which holds its lock, so a `start` right after raced it ("another hub serves here"). A `TERM` is a request: the row waits for it with `expect_exit` |
| `expect_exit` | `hub`, `pid` or `conn`, `code`, `signal`, `within_ms` (10000) | the process ended with this status (a `pid` must be one the scenario spawned; a `conn` one a `spawn_conn` started) |
| `file` | `path`, `exists`, `mode`, `owner` (`"user"` or a uid), `json`, `contains`, `count` (1), `at_most`, `lacks`, `within_ms` (5000) | inspect a file the contract names. A `*` or `?` in the last component picks the first matching name (`hub-*.jsonl`). `contains` waits up to `within_ms` until the file's text holds the string `count` times (a log is written a moment later), and then no more than `at_most` times when given (a line logged once); `lacks` is a string the text must not hold |
| `proc` | `pid` (a number, `$PID(hub)` or a capture), `part` (`"argv"`, `"environ"` or `"launch_env"`), `contains`, `lacks`, `except_var`, `refused`, `drop_ptrace` | a process's arguments, or the environment it started with, as the system shows them to the same user: `/proc/PID/cmdline` and `/proc/PID/environ` on Linux, `sysctl kern.procargs2` on macOS (which has no `/proc`). `launch_env` is the environment the harness gave a hub it started at exec (exactly those variables, nothing inherited): a non-dumpable hub's own `/proc/PID/environ` is not readable. An empty read fails (it would pass any `lacks`); `contains` is a string one of the entries holds, `lacks` one none may hold, except the entry `NAME=…` that `except_var` names. `refused: true` (with `environ` and `drop_ptrace`) checks the opposite: the read is refused (EACCES) to a process of the same user without `CAP_SYS_PTRACE` (`cat` under `setpriv` where the harness has it), which is how a non-dumpable process looks; on macOS (`PT_DENY_ATTACH`, which only an attach would show) it checks nothing |
| `write_file` | `path`, `text` or `json` (a JSON value; `{"$repeat": TEXT, "times": N}` expands, as in `send`), `mode` (octal string), `replace` | set up an input. An existing file is written in place, so a hub that watches it can read it empty; `"replace": true` puts a new file there in one step |
| `journal` | `conn`, `id` (the request id), `root` (the project), `path`, `base` (the text of a file on disk the editor opens: the first insert of a document the stream has not got), `at` (a char position), `deleted`, `inserted` | the user types into `path` as the editor does: it asks `streams/journal` for the file's document and its text events, then appends the change, as a writer it made for this run, to the editor's own journal (a file the stream has not got starts with a create); the hub takes the journal by itself, so a later `poll` reads the result |
| `sqlite` | `path`, `sql_file`, `sql: [...]`, `query`, `expect` | write a database (bundled SQLite): the statements of `sql_file` (a schema such as `$SCENARIOS/../fixtures/work-db-6.sql`), then `sql`; `query`'s rows (read on a read-only probe), as `[[value…]…]`, must match the pattern `expect`. The write never comes from a second writer of a live store: while a hub of the case runs on the file, the hub's store owner makes it (`__test_sql`, test-hooks: `work.db` and `search.db`); else a new file is made (`urdr::seed`), and an existing file that no writer holds is written under its writer lease (`urdr::seed_into`, refused while a store holds it) |
| `runner_listen` | `runner`, `record` (a runner registry record, JSON) | play a runner the hub links: bind `$ROOT/link/RUNNER.sock` and write the record beside it. After `root`, before `start`; the hub starts with `env` `{"DRGNX_TEST_RUNNER_LINK": "$ROOT/link"}` (a test-hooks build), seeds the record and dials the socket instead of ssh. `sh -c` commands of the registry all pass |
| `runner_accept` | `runner`, `conn` (default: the runner), `within_ms` (10000) | the hub's dial to the played runner becomes connection `conn`: its lines are the hub's frames, and `send` writes the runner's (`hello-ok`, `disk`, …). `expect` reads the hub's frames |
| `spawn_conn` | `conn`, `argv`, `env`, `cwd` | start a child (for example `drgnx mcp-bridge …`) whose stdin and stdout are connection `conn` for `send` / `expect`. `env` is its whole environment (`{}` is empty, never the harness's). Its stderr is kept in `spawn-conn-CONN.err` in the root, and a failed row's report shows its last lines and what the child waits on; it is killed at the scenario's end. `expect_closed` means its stdout closed; `expect_exit` with `conn` reads its status |
| `sql_expect` | `path` (`$DATA/work.db`), `sql`, `rows`, `within_ms` (0) | run a read-only query and match its rows (`[[value…]…]`) against the pattern `rows`; with `within_ms` the query is asked again until they match (a state the hub reaches in the background) |
| `db_digest` | `path` (`$DATA/work.db`), `capture` or `same_as`, `except` (tables, each with a reason in the row) | a digest of every table (row count and sha256 of its rows); `same_as` fails when any table appeared, went or changed since the capture |
| `capture_file` | `path`, `capture`, `json_path`, `within_ms` (5000) | read a JSON file (waiting for it to exist) and capture the value at `json_path` (dot-separated keys and array indexes, `$` or absent: the whole file), for example a socket path a helper wrote |
| `pid` | `capture`, `alive` (true), `within_ms` (5000), `stays_for_ms` | a captured pid is (or is no longer) running; a reused pid does not count. With `stays_for_ms` a pid that is running must stay so that long (a signal sent a moment ago has landed by then) |
| `class_matrix` | `table`, `args`, `env`, `agent`, `last`, `within_ms` | every method of `table` (`{method: [classes]}`, `class-matrix.json`) gets `{}` from `user` (a valid hello), `service` (no hello) and, with `agent: SID`, `agent` (that session's socket, which `args` such as `["--agent-socket", "s1:j1"]` makes the hub serve). A listed class must not get `not-allowed`; any other must. The step starts its own hubs with `args` and `env`: one for the table, and for each method of `last` (default `restart`, `shutdown`, which a user call runs) one per class |
| `bad_params` | `conn`, `registry` (a file; none: the registry in code, as `drgnx methods --json` prints it), `within_ms` | every method of the registry with required params gets `{}` and a wrong type for its first required key (`true` where a list belongs, else `[]`) on `conn`; each must be `invalid-params` with a `path` (one of the required keys, then that key). `hello`, and a method whose classes leave out `user` (`mcp/attach`), go on a fresh connection (service class) each time |
| `measure` | `name`, `repeat`, `steps` | times the steps, `repeat` times, and records the milliseconds for `--perf` (nothing when the row's bound runs out first) |

**No wall-time waits.** The loader (`scenario::parse`) refuses a row that judges by wall time, with the line and what to
use instead. Under load a wall-time wait is too short and the row goes red for no fault of the hub; a quiet that nothing
proves passes while the hub is merely slow.

- `expect_silent` and `count_events` name with `after` the `label` of the last `expect`, `expect_next` or `poll` on
  their connection: the event that proves the producer is done (a turn's last `agent-step`, the answer to the request
  that made the change, a `__test_advance` answer with `busy: []`, a `ping` answered on that connection after the
  hub queued what it would send). A quiet after it is a claim, never a wait.
- A `run` step never sleeps (an unquoted `sleep` in its `sh -c` script, or `sleep` as its program). Wait for the named
  state with a bound instead: `file` with `contains`, `poll`, `expect`, `sql_expect` with `within_ms`, or a `run` of the
  check itself with `retry_ms`. A `sleep` quoted in the script is a fixture program's own text and stays.
- A delay before an assertion becomes a wait for the state the assertion reads. Time the hub keeps (its ticks, the
  pacing of snapshots, a typing pause) passes with `__test_advance` on a `--test-clock` hub: an advance returns only
  once the tasks it woke have settled, so N advances with `busy: []` prove N steps ran.
- The one exception is a quiet window inside a `measure` step: there the window is the quantity measured (a perf row's
  idle CPU), not a judgement.

**`ratatoskr-mock`** (`conformance/src/bin/`, std only; `$MOCK` is its path, beside `domr`) stands in for the network:

- `acp --as claude|codex|kimi|dsh|agy [--script FILE] [--log FILE] [--llm URL] [--refuse-mode MODE] [--state DIR]` is a scripted ACP agent on stdio
  (`conformance/src/mock_acp/`, the stand-in for the outside agents' CLIs; wire of `agent-client-protocol-schema
  =1.12.0`). A prompt's lines are its program: `tool:read|edit PATH`, `tool:exec CMD`, `tool:run CMD` (pending first, so the call lasts as long as CMD), `tool:write N` (a Write of N bytes of input), `ask:permission KIND`,
  `call:MCPTOOL JSON` (through the first stdio server of `mcpServers`), `decide TEXT` (`work op=decide`),
  `commit MSG`, `sleep-loop` (asks to run `sleep 30; pgrep …`), `silent N` (a `session/cancel` ends it),
  `crash` (exit 3); anything else is echoed. `--script` gives the n-th prompt its n-th line. Every answer carries
  `_meta.turnId` (`t1`, …); chunks carry `messageId`; the terminal capability is never used. Personalities: claude
  (`close fork list resume`; logs `_meta.claudeCode.options`; forks after a message; `usage_update` with cost and
  `_claude/rateLimit`), codex (same set; logs `-c` overrides of argv; forks at a turn; `usage_update` and
  `_codex/rateLimits`; its answers that open a session report `modes` as codex-acp 2.5.0 picks them: one of its four
  mode ids from `INITIAL_AGENT_MODE`, `agent` for an unset or unknown one, and `session/set_mode` to an unknown id is
  -32602; a `CODEX_CONFIG` with `approval_policy = "untrusted"` fails `session/new`, as Codex 0.165 refuses it), kimi (its answers that
  open a session report its four modes, `default` current, or MODE with `--start-mode MODE`; `session/set_mode` to
  another id is -32602, and a switch, or the prompt word `mode MODE`, sends a `current_mode_update`), dsh (an overlay
  `--patch` names is read as DeepSeek Harness 0.2.2 reads it: one that is not a top-level list of loader patches stops
  it before it speaks ACP, exit 1; its log has the policy, sandbox mode and asked kinds). `--panel FEATURES` (a comma
  list) adds drgnx's `_drgnx/panel` extension to any personality, as the org's adapter forks do: `initialize`
  advertises the features, the client's `_drgnx/context/drop|pin` and `_drgnx/compact/preview` are answered and logged
  (`{"panel": …}`), and the words `panel:context JSON`, `panel:contexts N`, `panel:before-tool JSON`, `panel:big N`,
  `panel:raw METHOD JSON` and `panel:preview JSON` send the extension's messages (answers logged as
  `{"before_tool": …}`). `--refuse-mode MODE` refuses `session/set_mode` to MODE (a lock that does not hold; the
  `agent-locks` rows); other modes are accepted. `--log` is JSONL, each object's keys in the order the mock writes
  them however it was built (domr turns on serde_json's `preserve_order`), so a row may match a logged object as text;
  `--llm URL` POSTs
  to a `ratatoskr-mock llm` once per turn, so its log counts requests; `--llm env` POSTs to the agent's own gateway
  instead (`$ANTHROPIC_BASE_URL/v1/messages`, bearer `$ANTHROPIC_AUTH_TOKEN`, as Claude Code on a gateway profile).
  `--state DIR` keeps each session's history in
  `DIR/<sessionId>.json` (at its start and after every turn); `session/fork` and `session/resume` read a session this
  process does not hold from there, so a second process forks or resumes it (ids skip the ones the folder holds). A
  fork's log line names `from`, `level`, `messageId`, `kept`, `turns`, `cwd`, `mcpServers` and `claude_options`.
- `acp --replay DIR --as KIND [--speed N] [--misses FILE] [--roots JSON] [--strict]` is an outside agent replayed
  from a recording's `acp/<n>.jsonl` (`mock_acp/replay.rs`, [recordings.md](recordings.md#the-acp-replayer)): it
  claims a recorded connection, waits for each line the hub sent live, answers as the agent did, makes its MCP calls,
  lands its worktree changes and re-sends its model calls through the gateway; anything else is a miss (-32099, a
  line in FILE, exit 3). A hub started with `DRGNX_REPLAY` gives every agent profile this command.
- `http-serve PORT TEXT` prints `MOCK-HTTP-PORT N` and serves on 127.0.0.1:PORT (0: any free port) a page whose title
  and text are TEXT, and `/download`, TEXT as an attachment: an agent's dev server inside its sandbox, or a site on the
  host's loopback.
- `cdp-drive URL…` is an outside agent's browser tool: it runs Playwright MCP (`node
  /opt/pw-mcp/node_modules/@playwright/mcp/cli.js`, the browser test image's) over stdio with its own environment, so
  Playwright reaches the browser that `PLAYWRIGHT_MCP_CDP_ENDPOINT` names (never in an argv), and for each URL calls
  `browser_navigate` and `browser_snapshot` and prints `TITLE <the page's title>` or `ERROR <url>: <why>`; it exits 1
  when any failed.
- `llm --script FILE [--log FILE] [--tls CA_FILE] [--parent PID]` prints `MOCK-LLM-PORT N` and serves a scripted
  provider on 127.0.0.1. With `--tls` it makes a certificate authority and a
  leaf for `localhost` and 127.0.0.1 at start (`rcgen`), writes the CA's certificate (no key) to CA_FILE, prints
  `MOCK-LLM-CA CA_FILE` before the port line and serves TLS; the keys never leave its memory, so no test key is
  committed. Without it, plain HTTP. FILE is a JSON array
  of answers `{path, match?, status (200; 0 = never answer), delay_ms, body ("{}"), headers {name: value}, once,
  chunks [[delay_ms, text]…], content_type, no_end}`. The first answer whose `path` is a prefix of the request path and
  whose `match` occurs in the body answers; none: 404 `{}`. `chunks` streams (the head at once, no length, each text
  after its delay, then the close; `no_end`: the connection is dropped instead). The log is JSONL:
  `{"request": {method, path, headers (lower-case names), body}}` per request, then `{"closed": true}` when the client
  hangs up before the answer ended (with `--print-closed`, the mock also prints `MOCK-LLM-CLOSED` then, for a test to
  wait on). It ends when `--parent` is gone.
- `llm --replay DIR [--speed N] [--misses FILE] [--parent PID]` prints `MOCK-LLM-PORT N` and answers `/p/ID/REST`
  from a recording's `llm.jsonl` ([recordings.md](recordings.md)): the request's match key, recomputed with the
  current normalizers, picks the first unused exchange recorded with it, answered chunked with its status, stored
  headers and chunks (each after its recorded gap times N, default 0) and ended as live ended. None: 500
  `x-drgnx-replay: miss`, a `replay_miss` error naming the nearest exchange and its first differing path, and a line in
  FILE. A hub started with `DRGNX_REPLAY` starts it and points every provider at it.
- `proxy [--log FILE]` prints `MOCK-PROXY-PORT N`; `CONNECT host:port` is logged (`{"connect": "host:port"}`) and
  tunnelled, anything else gets 405 (`{"refused": "METHOD TARGET"}`).
- `hf --dir DIR [--log FILE] [--cut FILE BYTES] [--bad FILE] [--location URL] [--no-range]` is the model host. It prints
  `MOCK-HF-PORT N` and `MOCK-HF-CDN-PORT M`: `/…/resolve/REV/FILE` on N answers 302 to `FILE?sig=1` on M, as the real host
  sends a download to its CDN, or to URL with `--location`; M serves DIR's files and honours `Range: bytes=START-` unless
  `--no-range`. `--cut` stops the first response for FILE after BYTES, `--bad` flips FILE's last byte. The log is JSONL:
  `{server, path, range, credentials}` per request.

**Variables** in strings: `$HUB_BIN` (the hub under test), `$MOCK $ROOT $HOME $RUN $STATE $DATA $CONFIG $SOCKET $SOCKET_DIR $BACKEND_SOCKET $CAP $LOCK $PID(hub)
$HARNESS_PID` (of the step's `hub`, else the latest started; `$BACKEND_SOCKET` is where an older hub's backend child
kept its socket, for a row that plants its leftovers), `$SCENARIOS` (the scenarios' directory, absolute: its
`fixtures/`), and `$NAME` for a capture. The root's variables (`$ROOT $HOME $RUN $STATE $DATA $CONFIG $SOCKET $SOCKET_DIR
$BACKEND_SOCKET $CAP $LOCK`) exist once a `root` or `start` step made the root: a step before one that names them fails the row
(it would take the text literally, and a file step would make a directory called `$ROOT`). A string that is just `$PID(hub)`,
`$HARNESS_PID` or a capture keeps its JSON type (a number stays a number). Agent sockets are
`$SOCKET_DIR/s/SID/hub.sock` (`paths::session_dir`).

**Patterns** are JSON. An object matches when it has every key of the pattern (extra keys are fine). Arrays match element
by element and in length, unless the pattern is `{"$contains": [...]}` (every listed pattern matches some element) or `{"$each": PATTERN}` (every
element matches PATTERN; an empty array does: `runners/disk-user-only` says every machine is the hub's own, whose row
comes when its disk pass finds an item).
Special strings: `"$any"`, `"$string"`, `"$number"`, `"$hex64"`, `"$absent"` (the key must be missing), `"$capture:NAME"`
(matches anything, remembers it) and `"$NAME"` (equal to the value captured earlier); `"$NAME#1"` (a captured string
followed by more text, such as a task id `JOB#1`) is the capture with that text appended. `{"$text": "needle"}` matches any value with a string inside it, at any depth, that holds the needle: a `view-patch`'s rows by what they say, whatever the ops around them. Numbers match by value, however they are spelled (`0` and `0.0`).

**The `hello` proofs** are computed by the harness itself, with its own HMAC-SHA256: the client proof is
`HMAC(cap hex as ASCII, "drgnx-hub client " + hub_nonce + " " + client_nonce)` and the hub's is
`HMAC(cap, "drgnx-hub hub " + client_nonce + " " + hub_nonce)`, both as lowercase hex. The cap is read from
`hub-HASH.cap`, beside the socket.

### Where the socket is: one fixture

The data directory and the socket path are computed in one place (`crates/runstav/src/paths.rs`, for the hub and the
harness alike): only an absolute environment value counts; names are normalised as `expand-file-name` does it, oddities kept (`/a/../../b` is `/../b`, `//a` stays `//a`); `sha1` of the data directory
(with its trailing `/`), cut to 8 hex digits, names `hub-HASH.sock`; it is under `$XDG_RUNTIME_DIR/drgnx/` when that is a
directory, else under `<state>/hub/`; a path over 103 bytes goes to `<tmp>/drgnx-hub-UID/`, where `<tmp>` is the first
of `TMPDIR`, `TMP`, `TEMP` that is set, else `/tmp`. The code reads those variables itself, not a platform temp-directory call:
on macOS that starts as `getconf DARWIN_USER_TEMP_DIR` when none of the three is set, and a user can change it, so only
the environment gives one answer. A relative value is out of scope.

`test/fixtures/hub-socket-cases.json` holds cases `{env, data_dir, socket}` (`$UID` stands for the uid); the Rust tests
`paths::tests::socket_cases_fixture` (in the harness and in `runstav`) read it. To add a case, measure it from the
code's output and put the result in; never write an expected value by hand.

### Testing the harness

`cargo test -p domr` covers the parser, the matcher, the paths, the proofs and, in `tests/harness.rs`, whole
runs against a scripted hub (a small hub inside the test binary). `test/conformance/self/*.jsonl` are the harness's own
rows: they test the harness's verbs against whatever hub it is given.

### The basic rows

The first rows pin what a hub does at its socket. Each `connect` takes the default `"as": "user"`, so the hello is
done for them.

| Group | Rows |
|---|---|
| `framing/` | `one-object-per-line`, `line-over-1-mib-closes`, `malformed-line-with-id-gets-an-error`, `malformed-line-without-id-is-dropped` |
| `basics/` | `ping`, `agents-list-empty`, `shutdown-ends-the-hub`, `a-second-hub-exits-3` (a second hub on the same data dir exits 3); `status-shape` is `status-shape-v1`'s |
| `events/` | `since-shape`, `subscribe-relays-events` (a proposed then stopped job: its event's `data` is a JSON object, from `events/since` and as an `events` event) |


### Ratatoskr's server-core rows

`v1` rows pin the server core ([hub.md](hub.md#the-control-socket)):

| Group | Rows |
|---|---|
| `framing/` | `a-partial-line-then-eof-closes-only-that-connection` |
| `basics/` | `two-hundred-connections-each-get-an-answer` |
| `lifecycle/` | `socket-dir-0700-cap-0600`, `sigterm-removes-socket-and-cap`, `parent-pid-gone-ends-the-hub`, `a-runtime-db-of-another-schema-is-deleted`; a leftover planted by the row: `a-stale-backend-lock-is-removed` (no obstacle) |
| `security/` | `another-uid-is-refused` (`sudo`: as root in the Fedora 45 test image, or through passwordless sudo on macOS) |

```
cargo build --locked --manifest-path Cargo.toml -p ratatoskr -p domr --features ratatoskr/test-hooks
cargo test  --locked --manifest-path Cargo.toml -p ratatoskr --features test-hooks
target/debug/domr --hub-bin target/debug/drgnx --scenarios test/conformance --only 'lifecycle/*'
```

`tests/server.rs` starts the real binary in roots under `$TMPDIR`. It covers two hubs on one lock (the second exits
3), the cap (64 hex, 0600, gone after SIGTERM, never in the log) and the lock file's `PID START_TIME`. With
`test-hooks` it also covers a reader that stops while a `__test_flood` of 32 MiB comes. That reader is dropped past
16 MiB while another reader gets every line. In CI the `conformance` step runs every row in the Linux job
and the macOS job.

### The v1 rows

Rows with `"requires": ["v1"]` (all of them) run against Ratatoskr:

| Group | Rows |
|---|---|
| `params/` | `bad-params-are-refused-with-a-path` (`bad_params` over the registry in code), `named-types-refuse` (ids, absolute local paths, a 17-item `env/set`, an uppercase nonce: each `invalid-params` with its path), `duplicate-key-refused`, `unknown-keys-dropped-and-listed` |
| `hello/` | `challenge-on-accept`, `valid-proof-makes-user-and-hub-proves`, `wrong-proof-refused-and-logged`, `replayed-hello-is-refused` (SB-T12-6), `no-hello-is-service`, `newer-proto-refused`, `a-second-hello-is-refused`; with `test-hooks`: `an-agent-socket-is-agent-class` |
| `debug/` (`test-hooks`) | `start-select-stop` (trust first, then launch.json's `pickString` input, a wrong answer refused at `inputs`; the mock adapter `drgnx debug-mock` started over stdio from the user's `adapters`; a stop's `debug-frame` with `open: true` and `debug-state`; `debug/select` of the caller's frame; `last`; `debug/control stop` and `debug-ended`) |
| `class/` | `matrix` (`test-hooks`: `class_matrix` over `class-matrix.json`, the agent class through `--agent-socket s1:j1`) |
| `agents/` (`test-hooks`, probe) | `probe-answers` (a mock ACP agent answers `agents/probe` with its name and version; no session; an unknown profile and `wait_s` over 60 are `invalid-params`), `probe-times-out` (an agent that never answers: `ok: false`, "did not answer within 1 seconds"), `probe-bad-command` (a missing program, and one that exits 7 with a line on stderr: `ok: false`, the status and the stderr tail), `send-if-free-never-interrupts` (`agents/send` with `if_free` on a busy steer-mode session: false, nothing queued, steered or cancelled; on a free one: a turn) |
| `hub/` | `env-set-served-by-the-front` (no backend: the front answers, a `PATH` that is no list of absolute directories is `invalid-params`), `env-set-applies-path` (the next job's `PATH` has the sent directory), `env-set-refuses-key-names` (a secret-looking name and a provider's key variable are left out of `applied` and out of the job's environment), `env-set-refuses-path-rule-names` (`HOME`, `TMPDIR`, `XDG_RUNTIME_DIR`, `DRGNX_DIR`, `SSH_AUTH_SOCK` are left out of `applied` and out of the job's environment; a plain name is kept) |
| `errors/` | `every-error-has-a-code` (each code but `schema`; a refused notification gets no answer), `empty-lists-are-arrays` (A-17: an empty list is `[]` on the wire, never null), `results-match-schemas` (a populated store: a proposed job, a review card, a mock agent session with entries; every read method answers without `internal`; `test-hooks`) |
| `readonly/` | `a-newer-work-db-refuses-writes` (work.db at schema 99: `schema` for a writing method within the 2 s tick) |
| `basics/` | `status-shape-v1`, `events-since-without-a-work-db`, `events-since-from-the-store` (rows written into work.db with `sqlite`) |
| `gateway/` ([hub.md](hub.md#registrations)) | `register-keeps-only-the-hash` (the token's SHA-256, computed by `sh`, is the row's `hash`; `file_grep` finds the token in no file under the root), `a-gone-owners-registrations-are-pruned` (owner a `spawn`ed `sleep`, killed: `status --json` with `retry_ms`), `config-providers-refuses-a-bad-url`, `a-lan-http-provider-is-allowed-with-a-warning` (logged once after two calls: `file` with `count` and `at_most`; `doctor --json`), `a-spend-over-the-budget-is-recorded` (a request through the gateway to `ratatoskr-mock llm`, the spend row in work.db), `keys-are-never-on-disk` (`file_grep` over the hub's roots), `no-usable-step-is-refused`; with `test-hooks` too: `keys-only-on-a-user-connection` (service and agent connections), `spend-is-own-job-for-an-agent` (summed from work.db's rows) |
| `coord/` | the front's writes (`sqlite` makes a schema-6 work.db from `fixtures/work-db-6.sql`): `cards-settle-once`, `messages-send-held-by-version`, `events-add-is-broadcast-once`, `review-mark-and-its-event-commit-together` (a trigger refuses the second event: neither is written), `a-write-before-work-db-is-ready-says-so`, `a-newer-work-db-refuses-coord-writes` (a `sender` on `messages/send`: `messages/a-sender-is-refused`) |
| `graph/` ([store.md](store.md#parsed-entities-task-15a)) | `put-parsed-round-trip` (read back through the `node`, `file` and `link` rows; the same scan again writes nothing; a derived status; `gone`), `put-parsed-refuses-a-denied-source` (a personal-notes fixture under the row's HOME as a `file` source, a `spec` source and a plan's link end: refused whole, no row holds its canary or path), `record-twice-is-one` (keyed by the collected key) |
| `settings/` ([hub.md](hub.md#settings)) | `the-hub-reads-settings-el` (a profile and a provider of the user's join the built-in ones: `status.settings`), `no-editor-still-has-presets-and-profiles` (16 and 7 with no file), `a-package-entry-never-stops-the-hub` (entries of any shape the hub does not know: no problem), `a-broken-file-gives-strict-agents-and-last-good-providers` (the file breaks; the next `mcp/session` reads it again: a `notice`, the profile gone, the provider kept from `kv`, and the same after a restart) |
| `lifecycle/` (Task 16) | `ensure-starts-once` (two `ensure`s at once with no supervisor: one hub), `stop-ends-it`, `kill-9-then-ensure-restarts`, `stop-ends-a-non-dumpable-hub` (`test-hooks`: `--test-ignore-shutdown`, so `stop` reaches its SIGTERM through the listener's pidfd; `drop_ptrace`), `stop-never-signals-a-forged-argv0` (`test-hooks`, `linux`: the lock's text rewritten to name a `sleep` started as `exec -a ratatoskr`, with its true start time; `stop` exits 1 and both live), `stop-with-a-stale-lock-signals-nothing` (a lock file naming a live `sleep` that nobody holds: not running, no signal) |
| `restart/` | `the-restart-method-exits-75`, `a-self-detached-hub-re-execs`; with `test-hooks` (a running turn of a mock agent is what keeps the hub): `a-changed-binary-sends-the-notice`, `a-busy-session-delays-it`, `a-missing-or-broken-new-binary-never-restarts` |
| `reaper/` | `a-recorded-orphan-is-killed-at-start` (`linux`: the row plants a `runtime.db` record for a live process of its own group, as an older hub's backend child left one; the next hub kills it within 4 s and logs it), `a-row-without-a-pid-is-dropped-and-kills-nothing` (NULL rows in `runtime.db`: removed, nothing signalled) |
| `mcp/` | the coordination tools on session sockets and outside bridges ([hub.md](hub.md#sessions-and-their-sockets)): `the-session-directory-is-private`, `a-gone-owners-sessions-are-closed` (a `spawn`ed owner killed), `a-closed-session-is-gone`, `an-unknown-tool-is-32602`, `a-fifth-connection-is-closed`, `a-session-socket-is-its-identity` (an `agent` argument changes nothing), `an-outside-bridge-is-ext-and-unverified`, `sessions-come-back-after-a-restart`, `bad-argument-is-a-tool-error-with-its-path`, `modern-and-legacy-handshakes`, `tool-writes-are-broadcast-as-events`, `drgnx-agent-in-the-environment-is-ignored`, `search-tools-read-the-index-only` (a session's `search.sock`: fourteen tools, `code op=index` and `code op=status` answer, a pause or delete tool is unknown), `search-files-answers-rows` (the `files` tool and `search/files` with no view answer the ranked paths; a `view` argument is refused); with `test-hooks`: `attach-needs-service-or-gets-not-allowed` |
| `bridge/` | `drgnx mcp-bridge` ([hub.md](hub.md#the-mcp-bridge)), a copy of the hub under test (`install_bin`) run by `spawn_conn`: `outside-refuses-an-untrusted-directory` (the socket's directory at 0755: exit 1, the reason on stderr); more: `survives-a-hub-restart` and `survives-a-hub-restart-modern` (the gate rows: a TERM, a start on the same root, the next call works; both eras), `an-in-flight-call-is-an-error-never-a-retry` (a call to a STOPped hub, then KILL: the went-away tool error, one event after the restart), `a-call-while-away-waits-then-errors`, `tools-list-from-the-cache-while-away`, `drgnx-agent-in-the-environment-is-ignored`, `outside-is-service-class-and-ext`, `stdin-eof-ends-it`; with `test-hooks` (`--bridge-backoff-ms`, `--bridge-give-up-ms`): `gives-up` |
| `panel/` | what the agent panel reads from the hub: `tool-output-pages` (a 600000-byte output reaches the editor as head, tail and `outputBytes`; `agents/tool-output` pages it, 256 KiB at most, `truncated` only when the answer is short) |

All rows run with one command:

```
cargo build --locked --manifest-path Cargo.toml -p ratatoskr -p domr --features ratatoskr/test-hooks
target/debug/domr --hub-bin target/debug/drgnx --scenarios test/conformance
```

Run it as a child of a shell (`bash -c '…; exit $?'`) in a container: the outside-agent rows need the harness to have
a parent process, which the container's first process has not.

Paths: the agent sockets are `<root>/run/drgnx/s/SID/hub.sock`; past 103 bytes (sized for the longest session socket,
`gateway.sock`) a session dir goes to `<tmp>/drgnx-hub-UID/s/SID/`.

`test/conformance/class-matrix.json` is not a row: it is the hand-written class table (`{method: [classes]}`) that the
registry's test and the `class_matrix` step read.

### The real-start rows

A test-hooks hub starts every agent session unsandboxed (`spawn_spec`'s test launch), so no other row runs the launch a
user gets. `real-start/*` rows (`requires` `real-sandbox`) run against a **release** hub on a host whose sandbox starts:
`cargo build --release -p ratatoskr -p domr`, then `domr --hub-bin target/release/drgnx --scenarios
test/conformance --only 'real-start/*' --require-all` (a Linux host with bwrap and user namespaces, a VM, or a podman
container with `--security-opt unmask=ALL`). Against a test-hooks hub, or where `sandbox check` fails, they are
excused skips that name the reason.

| Row | Proves |
|---|---|
| `an-agent-starts-sandboxed` | the editor's shape (a project cwd, no task) through `launch::spawn_chat`, Gleipnir's validation and the sandbox: the mock agent is a link in `~/.local/bin` to a versioned install under `~/.local/share/claude/versions` (Claude's own layout), so the [toolchain roots](gleipnir.md#toolchain-roots) must be bound for it to exec; it answers a prompt, cannot write the home, `agents/get` says `enforced: true`, and `agents/stop` leaves no process and no session dir |
| `the-agent-drives-its-browser` | (also `chromium`, `playwright-mcp`: Landlock ABI 9, the browser test image) the agent browser as a user gets it: under Autonomous the agent runs `ratatoskr-mock cdp-drive` with the endpoint from its environment and reaches its own `http-serve` on local port 5173 inside the sandbox; a server on the host's loopback, as `host.drgnx.internal:PORT`, is refused with one `browser.private` card offering `session`; settled `session`, the retry reaches it and a second retry makes no card; `agents/stop` leaves no Chromium, no session dir and no `drgnx-session-SID` scope |
| `no-browser-below-abi9` | [OD1](hub.md#the-cdp-broker): a session whose host cannot give it a browser starts without one: a notice with the fix, `browser_why` in `agents/get`, no endpoint variable in the agent's environment. Below ABI 9 the kernel is the reason; on ABI 9 the row's setting names a missing program, so it holds on every kernel |
| `local-network-access-smoke` | (also `internet`: the gate only, once) Playwright opens `http://example.com/` through the web proxy under Autonomous; whether Chromium's Local Network Access blocked the proxied fetch is in the agent's `drive.out` (a block is a deferred item, not a red) |

A chat's project cwd is read-only to the session, so the rows' agent writes what they read back (`endpoint.out`,
`drive*.out`) in its scratch dir, `$TMPDIR/drgnx-scratch-UID/SID` of the hub's `TMPDIR`, and Playwright MCP's
snapshots go to a temp dir `cdp-drive` removes. CI's sandbox lane (`escape-host` in `runtime.yml`) runs these on its runner: the first and the third run there (bwrap,
user namespaces, a kernel below ABI 9), the browser rows are excused skips. The Fedora VM runs all four at the gate.

### The real browser tests

`ratatoskr/tests/browser_real.rs` (`test-hooks`) runs the CDP broker against real browsers, one test per kind:
Fedora's `chromium-headless` (the headless shell) and the full `chromium`. Each starts `drgnx browser-host
--unconfined` with the real program, a broker over it, and `ratatoskr-mock cdp-drive` as the agent, which navigates a
`data:` page and an `http-serve` page; a raw CDP client of the test then checks that `Target.exposeDevToolsProtocol` is
refused, that a download lands in the browser's own `downloads/` with its `Browser.downloadProgress` event and the
broker's `Download`, and that a page the agent left paused (`waitForDebuggerOnStart`) loads once the agent's websocket
closes, and that a worker which attached paused under a session runs once that session is detached without being told
to (what the broker relies on for a target that attaches under a session the agent already left: it records it as
closing and sends it nothing). It prints whether the hub's `Target.attachToBrowserTarget` worked on that Chromium, or the fallback ran.

It runs only with `DRGNX_TEST_REAL_BROWSER=1`, in the browser test image (`test/container/browser/Containerfile`: the
image the Rust tests run in, plus Chromium, Node and Playwright MCP pinned in `/opt/pw-mcp`), with `ratatoskr-mock`
built beside `ratatoskr`; with the variable set, a missing browser, Node or Playwright MCP fails the test.
`DRGNX_TEST_RECORD_DIR=DIR` writes the browser side of each run to `DIR/real-KIND.jsonl`, which `heimdall`'s tests read
from its `tests/data`. No page comes from the network: `http-serve` serves them on loopback, which Chromium reaches
without its proxy.

### The perf rows

`perf/` rows (`requires` `v1` and `perf`) run only with `--perf OUT.json`; without it they are skipped, and
`--require-all` lets that be. Each is a `measure` step; the file lists every sample and the median. Most have no
budgets (a recorded baseline, not a regression gate); the `agents-*` rows check theirs in the row.

| Row | Measures | Samples |
|---|---|---|
| `start` | starting the hub to its first answered `ping` on a proven connection | 1 |
| `hello-round-trip` | `ping` and its answer on a proven connection | 100 |
| `a-1-mib-request-line` | an `env/set` line of about 1 MiB read and decoded: its 16 values of 32 KiB re-encoded, answered by the front, a 500 KB unknown key dropped | 20 |
| `mcp-tool-call` | `tools/call work op=inbox` over a session socket (initialized, `hello` called once before) | 100 |
| `coord-write` | `events/add` through the main socket, answered with the new id | 100 |
| `gateway-added-latency` | an agent's `POST /v1/messages` to the mock provider, head read: `direct-first-byte` against the mock, `gateway-first-byte` through the gateway with an agent token (the difference is the gateway's) | 50 each |
| `gateway-editor-fim-latency` | the editor's FIM-sized request, a 2 KiB `POST /completions` with a 64-token answer: `direct-fim` against the mock, `gateway-fim` as `/p/mock/completions` with the editor token; compare the median and p95 | 100 each |
| `walk-4-hops` | `graph/neighbors` four hops, out and both ways, on graph B (10^5 entities, about 10^6 links, 6 kinds; seeded into the running hub's store) | 20 each |
| `group-commit` | eight connections each send an `events/add` and wait for all eight answers (one round, group-committed) | 500 |
| `as-of-churn` | `graph/neighbors` as of a tx inside 200,000 versions of one link, one hop and two, and the same hop now | 20 each |
| `find` | `tasks/find` on 10^5 tasks: a word 1,000 hold, and a word one holds | 20 each |
| `agents-streaming-20` | 20 mock agents stream at once (25 chunks and 25 tool calls each) with an editor subscribed, 100 `ping` round trips meanwhile. **Budgets in the row** (`/proc`, Linux only): the hub's CPU (utime + stime) under 40 % of one core over the window, resident set under 400 MB. The ping samples are the keystroke-latency proxy (p95 < 16 ms, judged on the desktop lane) |
| `agents-idle-20` | 20 idle mock agents for 10 s: the hub's CPU under 3 % of one core (budget in the row) |
| `hook-overhead` | one permission request (an edit the matrix allows), `permission-bare` with no rule subscribed and `permission-hooked` with one annotating rule; the added cost is the difference of the p95s, bound 5 ms | 100 each |
| `hook-overhead-parallel` | eight permission requests sent before the first answer is read (`ask:burst 8`, as Claude issues parallel tool calls), `burst-bare` and `burst-hooked`; none is refused as busy (the turn says `burst: 8/8 allowed`), same 5 ms bound on the difference | 50 each |
| `ability-20-sessions` | 20 sessions started with a plugin ability (each holds a `drgnx-plugins` server): the `ping` round trip, `ping-no-sessions` before and `ping-20-ability-sessions` with them idle; bound 100 ms | 200 each |
| `search-write` | the Search view's write path on 500 files of 20 matches (10k), none open: `search-edit-set-10k` the edit set (`search/edits`; spec §8: 250 ms), `search-apply-500-closed` the edit set and its write on disk to `search-change` (1.5 s, disk-bound) | 5, 1 |
| `search-preview` | `search/preview` of a 2,000-line file with 50 matches: its diff, hunks and groups (spec §8: 15 ms) | 50 |
| `search-handoff` | `search/handoff` of 1,000 ticked matches in 100 files to a live mock session, to its answer: the brief built, the hand-off recorded, the prompt sent (spec §8: 100 ms) | 20 |

The three plugin rows only measure; their bounds are judged at the gate, from a run pinned with `DRGNX_PERF_CPUS=4`
(`builder-run.sh perf-exclusive.sh …`), never from a whole-machine run.

The writer-level group-commit number, with `secure_delete` on and off, is `urdr`'s ignored bench
(`cargo test -p urdr --bench group_commit --release -- --ignored --nocapture`).

```
cargo build --locked --release --manifest-path Cargo.toml -p ratatoskr -p domr
target/release/domr --hub-bin target/release/drgnx --scenarios test/conformance \
    --only 'perf/*' --perf perf.json
```

CI runs this on Linux and macOS and keeps the files as artifacts ([ci.md](ci.md)). Numbers are for a release build on a
quiet machine.

### The system rows (the agent core's exit criteria)

`test/conformance/system/*.jsonl` prove the agent core's exit criteria across groups, on mocks only (`ratatoskr-mock acp` and
`llm`; no live run). Each row says in its `doc` what makes it fail. Time-compressed rows shrink the hub's settings (the
silent limit, the idle close) and hold the build for a multiple of the limit instead of sleeping for minutes.

| Row | Criterion | Fails when |
|---|---|---|
| `three-providers-one-plan-under-balanced` | 1, 3 | a task starts on the wrong profile; an in-matrix action makes a card or waits; an ask runs without a card or the user's answer, or never reaches the event stream; Codex starts as a worker. Three providers means Claude, Antigravity and an API-key `:ai` profile; Codex's lock is proven (`CODEX_LOCK_PROVEN`), so a Codex worker starts as a fourth, enforced) |
| `a-manager-runs-the-plan` | 1 (the manager half) | the manager cannot start a worker per task through `agent_start`; a worker is not its child or not on its task; an in-matrix action makes a card or waits; the Antigravity ask runs without a card or the user's answer; a worker the manager asks to fetch (network, which the manager lacks) is allowed or asked; Codex does not start (a fourth, enforced child) |
| `mixed-providers-lease-clash-review-spend` | 7, 8 | a task is claimed by the wrong session; the overlap (an `overlap` card) is not carded once; a review is not handed to the reviewer profile; the job does not finish; a step lacks its turn id, log version, plan or task, or the two workers' steps do not name two providers; a worker's rollup differs from its step rows |
| `ten-minute-build-zero-requests` | 4 | any model request (supervisor, reminder, heartbeat) during the wait; the waiting agent is judged silent; the wake opens a new session |
| `stall-paused` | 5 | the stuck agent is not paused within its limit, or with the wrong rule or limit; the card names another session or is made twice; the waiting agent is judged, or its wait is not one `job-wait` step longer than the limit (steps are written when they close) |
| `cost-matches-records` | 6 | the budget adds each cumulative cost report to the last; a rollup differs from the step table; gateway request events, spend rows, `spend` and the status count differ |

Criterion 2 is the laundering rows (`exec/`, `locks/`, `grants/`, `matrix/`), 10 the `restart/*` rows. The perf rows
`perf/agents-*` are the hub half of "20 agents streaming": hub CPU and resident set from `/proc` with budgets in the row
(run with `--perf`), and ping round trips while they stream. The editor half (the mirror redraws at most once per frame;
keystroke p95 under 16 ms) needs a GUI session with a live hub and 20 mock agents; the hub already coalesces a session's
events to one `agent` and `agent-entries` pair per 50 ms. It runs on a pinned host's timing lane.

### The gateway rows

`test/conformance/gateway/*.jsonl` drive the real gateway (`ratatoskr`'s front, [bifrost](#bifrost-the-gateway)) with
`ratatoskr-mock llm` as the only mock, standing in for the provider (and `ratatoskr-mock proxy` for the proxy). A row
starts the mock with `spawn` and `capture_stdout`, hands the hub the provider table (`config/settings`, a global `drgnx-ai-providers` override) and, where the
provider takes a key, a canary (`gateway/keys`), takes a token (`gateway/register`, or `gateway/editor-token` for the
editor), and acts as the agent or the editor with `http`. The mock's JSONL log is what reached the provider; the
mock's answers are `fixtures/llm-*.json` or a `write_file` in the row. All rows are `v1`; run them with one glob per
`domr` run: `--only 'gateway/*'`.

- **The gate rows** (phase 3, design §12): `fallback-on-429-before-the-head`, `budget-pauses-a-lisp-job`
  (a git repo made with `run`, `fixtures/plan-budget.md`, `job/propose` and `job/approve`, a job
  registration with a budget that one priced request passes; a `card` event of kind `budget`, `job/status` `paused`,
  then 429 `budget_exceeded`; the job's own worker is held in its first turn, so the cost it reports cannot pass the
  budget before the request), `streaming-first-chunk-first`, `a-bad-token-is-refused-before-the-body` (a 20 MiB
  `Content-Length`, no body sent, 401 within 1 s), `proxy-from-the-environment` (`linux`: `HTTPS_PROXY` and
  `SSL_CERT_FILE` in the hub's environment, an https provider from `ratatoskr-mock llm --tls`, the proxy's `CONNECT`).
- **TLS:** `tls-with-the-system-store` (`linux`: the platform verifier reads `SSL_CERT_FILE`; a hub without the
  mock's CA gets 502 and nothing reaches the mock, a hub on the same root with `SSL_CERT_FILE` naming it gets the
  answer). Each TLS row sets `SSL_CERT_FILE` in its own `start` only, so CI sets nothing.
- **Chain and budget:** `no-proxy-is-respected`, `the-last-step-passes-its-refusal-through`, `every-step-failing-says-why`,
  `no-fallback-once-started`, `budget-refuses-at-equal`, `openrouter-restrictions-reach-the-body`,
  `a-hang-up-stops-the-upstream`, `request-events-and-spend-rows`.
- **Admission and sizes:** `host-check-on-loopback`, `a-session-token-is-refused-on-tcp`,
  `the-session-socket-serves-its-token` (`http` over `unix:`), `a-head-over-64-kib-is-431` (the 70,000-byte header comes
  from a `write_file` with `$repeat` and a `capture_file`), `a-body-over-32-mib-is-413`,
  `count-tokens-and-models-paths-pass`.
- **Keys:** `keys-are-never-on-disk` (`file_grep` over the hub's roots, the mock's log kept apart),
  `the-agent-never-sees-the-key`, `need-keys-after-a-restart`.
- **The editor's token:** `editor-chat-through-the-gateway` (the body byte for byte, the hub's key upstream),
  `editor-fim-through-the-gateway`, `editor-embed-through-the-gateway`, `editor-stream-through-the-gateway`,
  `an-editor-token-is-refused-on-the-messages-path`, `an-agent-token-is-refused-on-the-editor-paths`,
  `editor-requests-carry-no-restrictions`, `an-openrouter-base-keeps-its-v1`.
- **Not rows:** `no-proxy-is-respected` keeps a plain-HTTP provider (the connector tunnels through `HTTP_PROXY` for any
  scheme, so it proves the `NO_PROXY` rule without TLS). A kill -9 between a registration's row write and its answer is
  declined (phase 6's `op` rows are the target).

## Hrafn

`crates/hub/hrafn` is the code-search indexer. It is generic: it has no hub types, and the binary passes in its
paths. Its git and file-watcher doors sit behind the traits `Git` and `Watch` under the default feature `host`.

### The code store

`CodeStore::open(<state>/code/<project-id>.db)` opens one SQLite file through `urdr` (one owning thread, WAL, mode
0600, migrations as data). urdr's open is the one rule for a reset, as for every store (`urdr::reset_unless_schema`): a
file whose schema reads as another number is deleted and made again, and the next pass rebuilds it from the tree; a file
whose schema cannot be read fails the open and stays, so a read that fails (a store still closing in this process, a
disk error) never deletes the index. Schema v16 (the store keeps keys only: the vectors are in the machine-wide cache,
below):

| Table | Holds |
|---|---|
| `tree` | the worktrees with an overlay: `key` (history's worktree id), root, git dir, branch, head, `seeded_from`, git `door` (`cli`/`gix`), `state` (`seeding` with its reason in `why`, or `seeded`; how new the rows are is the hub's record, below, and never in the store), `last_used`, `index_stat` (the status of the tree's index file when its rows were made: with `head`, the stamp the gate compares) |
| `file` | one row per `(tree, path)`: git blob, class, language, generated flag, size, indexed time. `tree = 0` is the base checkout; a worktree has rows only where its blob differs from the base's, a NULL blob marking a path it does not have. The only per-tree table |
| `chunk` | `parse` (the parse key of the content it was cut from, below; no path), byte and line span, symbol, content `key`, `embed` flag, and `embed_text` (the only copy of a chunk's text, because `chunk_fts` is contentless) |
| `chunk_fts` | FTS5 over `symbols, doc, body`, contentless with `contentless_delete=1`; rowid = `chunk.id`; a trigger removes the row, and the chunk's symbols, with the chunk |
| `symbol`, `symbol_fts` | defined names with kind, span and lines, signature (`sig`: the definition's lines up to the one that names it, cut before a `{`), `parse`, chunk and definer (`id` an explicit rowid, so it survives `VACUUM`); a trigram FTS over the names |
| `ref` | the names a parse key's content uses: `(parse, name)`, how often (`n`) and the first 8 lines it is used on; `ref_name` (`name, parse, n`) finds a name's users and their counts on the index alone |
| `path_key` | the base's paths that want vectors and their directories (`dir/`), each with its path vector's `key` (v7) |
| `meta` | `urdr`'s table: the schema version, `chunker_version`, `parse_version`, `built_from` and the like |

**Shared content (schema 12).** Chunks, symbols and references are keyed by the **parse key**
`<blob>:<lang>:<generated 0/1>` (`FileRow::parse_key`), not by a path or a tree, and carry no path. The key is more
than the blob because the rows depend on the language and on the no-embed flag, which come from the path: the same
bytes under another extension or flag are another parse. Every `file` row with the same key (`file.parse`) shares one
copy, so sibling worktrees on one line, a rename and a copy cost one copy. A write is by content: a row is set, the
key is chunked only when nothing stores it yet, and the key the row named before is swept (its chunks, FTS rows,
symbols and references deleted) when no `file` row names it any more. There is no reference counter; the `file_parse`
index answers "is it still named". A query reaches content through the file: it joins `file f on f.parse = ROW.parse`
and keeps the row whose `(tree, path)` is the view's (`seen_through!`: the highest tree among the view's own and the
base), so the view's predicate is applied before the `limit`, the base view too. A text in two files is one chunk and
one ranked hit on every route (`META_SQL` and `KEY_CHUNKS_SQL` name its first path). There is no migration: a store of another schema version is deleted and recreated. A chunker
change or `index::reset` drops every worktree's rows and marks the trees `stale`.

**The token budget (`hrafn::tokens`).** No chunk text reaches the embedding model over the model's stated limit
(`max_tokens` of its fingerprint record), counted by the model's own tokenizer: the hub's llama engine (`/tokenize`,
`LocalEngine::count_tokens`, through `TokenCount`, set on the store by `Project::set_token_count`). There is no margin.
A text of at most `limit - 2` bytes fits whatever the tokenizer says (a token is at least one byte), so only a longer
text is counted. A file with a chunk over the limit is chunked again with half the character budget until every
embedded chunk fits (or the budget is 8 characters). Without an engine, or when counting fails, a text over the byte
bound counts as over.

**Worktree overlays** (`hrafn::overlay`). A worktree T's rows are the paths where its admitted blob differs from the
base's: a row naming T's blob, or a tombstone (NULL blob) where the base has the path and T does not admit it.
`seed`, `rediff` and `recheck(paths)` take a `Cx` (store, tree, root, T's git door, the base's `Config` and deny-list
check) and are idempotent. A seed or re-diff looks only at the paths that can differ: the symmetric difference of T's
HEAD tree and the base rows (by blob, no read), T's stat-dirty and untracked paths, and T's current rows; a path
stat-clean at a committed blob equal to the base's is decided without a read. Admission runs on T's own bytes with
the base's rules, so a file can be admitted in one view and not the other. A link is never admitted in any view,
through either door: a committed link is refused by its mode and a link on disk by the read, both before any hash
(the CLI door's `hash-object` would hash the target's content, gix the target's name). A blob the gix door marks
uncertain always gets its row. A file git does not convert (`TreeGit::filtered` says which do) has the blob of the bytes
read, hashed in the process, so its row names exactly the bytes chunked and nothing that happens to the file later can
fail the hash. A converted file is hashed by the door as it is when it runs, so after the hash it is read again: a hash
is kept only while the file still holds the bytes read, a file that changed is hashed again, and one still changing
after three rounds is left to the hint its write sends. A path that is gone when the door hashes it (an editor's
`X.tmp.N` renamed to `X`) is a gone path for that path alone, never a failed batch. A seed marks the tree `seeding`
and, in its last transaction, `live` with `head`, `branch` and `seeded_from`; one cut short is simply run again. Tier 1
moves every tree, a tree being seeded too, in the same transaction as each base change (a tree whose row equals the new
base content loses it; a tree with no row gets one naming the old content, a tombstone if there was none), so no tree
reads a file for it; and tier 1 neither reads nor chunks a parse key a worktree already stores. A diff drops a tree's
row where the tree equals the base only if the base still holds the blob the diff read (`Change::Equal`); a base that
moved the path meanwhile refuses the batch, and the diff runs again against the base as it is, at most
`overlay::BASE_ROUNDS` (8) times.

The redo is optimistic concurrency by version, not a poll: the one writer compares the base's blob with the one the
diff read, and the diff decides again. Only the diff can decide again, because the writer cannot put the old content
back: the base's write of the new blob has swept the old pair (no row names it), and the diff dropped the row without
reading the file. A seed that reaches the bound ends with an error, marks the tree `seeding` with the typed reason
`SeedWhy::BaseMoved` (`why` `base-moved`), and its answers carry the lag `seed-base-moved` (the base answers meanwhile);
the next question starts the seed over. Rejected: (1) a table of held old rows for seeding trees, which would keep the
old content alive for the writer to restore: a second place for one entity's state, and a new sweep reference; (2) a
base save that waits behind a running seed (the tier-1 lock): a seed lasts as long as its chunking, and every base
save and query would wait; (3) a re-check of the moved paths after the batch: the tree would be `live` with the stale
row meanwhile, which is a wrong answer that says it is exact.

**Views.** `hrafn::search(store, query, view, qvec, now)` (`qvec`: the fingerprint's `VectorCache` and the query's
vector) and `hrafn::lag(store, cache, view)` take a `View`: `Base`,
or `Tree(id)`, the base with T's rows over it. A path resolves to one `file` row per view (T's over the base's: at
most two primary-key probes), and a chunk or symbol is seen when that row names its parse key; every route (the pinned,
name, path, keyword and vector lists, and a hit's metadata) applies it before its `limit`, and the vector scan takes
the first chunk of a key the view sees. A tombstone hides the base's file; a tree's new file is in that tree only.
`now` reads the view's root (the caller builds it), so a hit is found again in T's file. The lag is the view's: the
base's counts the base's content only, and a tree's adds its rows' chunks and takes away the base chunks it
shadows, read through `chunk_parse (parse, embed, key)`; the answer's view line (`QueryView::line()`) says "worktree
KEY at HEAD: N files differ from the base at BASE (main checkout, with uncommitted files)" and then `exact` or what lags. `tests/view_query.rs` holds the plan rows: no route scans `chunk`, `symbol` or `file`.

**Worktrees in the hub** (`search::project`). `Project::view_for(root, touched)` resolves a query's root: the main
checkout (or a folder in it) is the base; a linked worktree is registered under history's `WorktreeId` (the same key
its watcher events and `file-version` records carry, and `tree.key` in the store), joins the project's one watcher,
and is seeded on first use, on the blocking pool under tier 1's lock. The answer is exact or says what lags
(**the gate**, `search::project::gate`, below). At most `RESIDENT_CAP` (16) trees hold
rows; the least recently used goes first (`tree.last_used` is strictly increasing); an evicted tree is seeded again at
its next query, and never answers from the base as if it were its own. On `ENOSPC`, or past the budget
(half of `max_user_watches`), the least recently used other tree gives its watch up and is checked at query time;
doctor names it. Watcher events of a tree re-check its paths, its git events re-diff it, and an overflow is a doubt of
every tree and re-diffs it. The history feed (`Project::feed`, attached when history first watches a tree of the
project) re-checks each version's path; a lagged receiver is a doubt of every worktree and re-diffs them. The hourly sweep
drops the overlay of a worktree `git worktree list` no longer shows, or whose folder is gone, and of one unused for
14 days, but never a `locked` one. A worktree is registered with its use in one write, and a drop (the cap's or the
sweep's) names the last use that it judged: the store refuses it when the worktree was used since. `search/query`
answers from the root's view (`base: true` asks for the base) with `view: {worktree?, differing_files, state, at?,
base?, lags}`, and `search/status` lists `trees` and the `watch` budget.

**The record of each tree** (`search::project::track`). One value, `Tracks`, says whether the rows of a tree are as new as
its files, for the main checkout and for each worktree, and nothing else does. It is in memory only: a restart begins with
a doubt of every tree. It owns the queue of the watcher's events, so an event and what it means for a tree are one step
under one lock, and it numbers what happens with one count that only grows. A tree has:
- its watch: not asked for, joining, on, or off with the reason (`not-watched`, `evicted`, `lost`). A tree asks again only
  after a loss, or when the query that asked went away;
- its last doubt: a moment from which the events do not tell all (`Doubt`: the open, a join, an overflow, a loss, new
  rules, a failed job). Only a listing that began after it ends it;
- its last event, and what a step has written or handed to a job of the tree.

A listing carries the ticket that was taken before it began (`Ticket`), and the two stay together until its rows are
written. So a listing that waited behind another pass never counts as newer than it is, and never undoes a save.

A query's **need** (`Need`) is a value: the last doubt and the last event at the moment it asked, or, with no proof, a
listing from now on. The state that the user sees (`TreeState`: `seeding`, `live`, `stale`, `unwatched`) is computed from
the record and the stage in the store.

**The gate** (`search::project::gate`; the cache rule of `AGENTS.md`: an answer is keyed by a version read at query
time, or says that it lags). Every query asks the watcher for its proof that it has sent every event up to now
(`Watch::cookie`: Watchman's cookie, a file made in the tree's gitdir whose own event comes back after every earlier one;
the project keeps the cookies that came back apart from the event queue, so no step can lose one), then reads its need,
takes the events of every tree in one step, and brings in what is still missing. For a worktree the main checkout and the
tree are proved together, before that step. The watcher is an accelerator, never the only way: with no proof, the tree is
listed. The gate also reads the stamp now: the commit HEAD names and the status of the index file (`hrafn::stamp`, two
small reads and one `stat`).
- The base: `index.lock` held, or a failed or unfinished pass, leaves the last pass answering and the lag says so. When
  something is due (a query has no quiet period), HEAD is not `built_from`, or the record says that the rows do not have
  the need, the files are listed and diffed (stat-bound), and a pass runs when a file differs or something was due. After
  it the gate asks the store again what waits: a file that changed under its pass, or a change that came meanwhile, is a
  lag (`base-pass`, with the files).
- A tree: `seeding` is seeded; one whose stamp (`tree.head`, `tree.index_stat`) differs from the stamp now, or whose rows do
  not have the need, is re-diffed. A seed that has not ended leaves the base answering (lag `seeding`); a check that has not
  ended leaves the stored rows (lag `checking`). A job of the tree that failed is a doubt, so each query checks the tree
  again until a seed or a check ends well.
- **A question does not wait for long work.** `GATE_WAIT` (150 ms) is the most that one question waits in all, for its
  proofs and for small edits, and the event that they are written ends the wait. A pass runs as a job of its own: the
  question that started it does not hold it, and a question that finds one at work waits for nothing. What is complete
  answers, and the lag says what is not. When only files changed since the rows were current, the record knows which
  (`Tracks::lacks`, up to 64), and the lag names them.
- **A worktree opens in the background.** The first question about it starts the opening (its row, its watch, its seed). When
  that does not end in the question's time, the base answers with the lag `seeding` and the name of the worktree. The main
  checkout proves its events during that wait, so such an answer does not say that the base lags too.
- **A project that opens for long** (after an update its index is changed to the new form and checked whole) answers a
  question after 1 s (`OPEN_WAIT`) with an error that says so and for how long the opening has run. The open goes on; a
  later question finds the project open.
- **A proof that does not come** costs one question. Its cookie file is removed, the log says it once with the cause, and the
  tree is listed for each question until the cookie's event comes after all or the tree joins the watcher again. The making
  and the removal of the file are jobs: a disk that makes it only after the question's time costs one question too, and once
  the file is there it is removed and the next question asks for a proof again.
- **An answer that asked for no vectors counts no chunks** (`hrafn::rows_lag`; `lag.chunks_total` is 0): the count goes over
  the whole store after each write, which was seconds of a question on a cold disk.
- **A question that took 1 s or more is in the log** (`search/parts.rs`), with its kind and the time of each part from 10 ms
  up: the folder, the settings and the sandbox's record, the gate (`view`, with `checkout`, `events`, `proof-file`, `proof`,
  `opening`, `pass` and `owed` in it), the exact matches, the lag, the engine, the newer vectors and the lists. Some parts are
  inside others or run at the same time, so they do not add up. The line has no word of the question and no path.
- The watcher says the truth about itself. A directory gone before its watch was added (`ENOENT`) is skipped, not a
  loss. A real loss (`ENOSPC`, another error) sends `WatchEvent::Lost{tree, why}`: the watcher drops the tree from its
  router, and the record has the loss before the event is in the queue, so a full queue (one `Overflow`) cannot drop it.
  The tree is `unwatched` with the reason `lost`, and it asks for its watch again at its next use, the main checkout too.
- A file that is there and cannot be read (`hrafn::unread`: its permissions, the disk) is not a deleted one. Its rows keep the
  text of the last read, and each answer of its checkout has the lag `unreadable` with its path. No event tells that it can
  be read again, so a query looks at these files, and at no others, before it answers; when one of them changed, the
  checkout is listed (or the tree checked) as after any change. The look has a bound: the status (`ctime`, mode, owner) of
  a file that was refused, with no open, and the first 64 files by path (`hrafn::unread::LOOKED`). A file past them stays
  in the lag's count until a save of it or the next listing.
- A change of the rules that say which files count (`.gitignore`, `.drgnx/search.toml`, `info/exclude`, git's own
  config) can let in a folder that has no watch. The tree joins the watcher again, which adds the missing watches and keeps
  the others, and its record has a doubt until a listing after that.
- `Freshness` (`hrafn::freshness`) is the value every answer carries: `at` (the tree's commit), `base` (the base's
  commit), and `lags`: typed (`LagWhy`: `seeding`, `seed-base-moved`, `checking`, `git-locked`, `base-pass`, `store-busy`,
  `owed`, `budget`, `unreadable`, `no-grammar`, `editor-unread`, `text-not-known`) with the first 8 paths and how many more.
  `QueryView::line()` (runstav) is the one text of it; every tool prints that line, and no text says "current" without
  having looked. No lag: exact. `unplaced` counts the editor's journals that cannot be read and name no file, and is no lag.
- The exact modes read a file that changed after the snapshot in its newer bytes, up to `newer_max` (64) files; its hits
  carry the blob of those bytes. The rest are `moved` and the answer is incomplete.

**The base checkout** is the main checkout unless the project's `drgnx-search-base` names another checkout of it
(a folder that is not one is warned about and ignored; when the project table cannot say it, the project does not open and
the next question asks again). Tier 1 lists, reads and diffs that checkout, `.drgnx/search.toml`
is read there at every listing, and it is the watcher's main tree; the main checkout is then a worktree like any other. The store keeps
the base's folder in `meta.base_root`: a different one at open resets the index (the trees with it), so the base is
built again and every tree re-seeds against it. The setting is part of the project's signature, so changing it opens
the project again.

**Ranked files in a view** (`hrafn::rank`). In a tree the file set is the base's paths less the tree's tombstones plus
its new paths: `base_paths` is the one shared list, `delta(view)` reads only the tree's rows, and `rank(base, delta,
query, n)` puts a basename that starts with the query first, then one that holds it, then a path that holds it. The
ranked query of render offload Task 21 (`search/files`) builds on these.

A vector's key is of its text alone: `KeyKind::key(text)` is sha256 over the length-prefixed version of the kind's text
(`chunk::EMBED_TEXT_VERSION` for a chunk, `PATH_TEXT_VERSION` for a path) and the text. `chunk::embed_text_and_key` is
the one place a chunk's text and key come from, and tier 2 sends that same text. The text carries no path, so a chunk
has one key in any path, branch, clone or repo; each fingerprint that embeds it adds one row to its cache, so a branch
switch back, a move, a copy or another clone embeds nothing.

FTS5 has one tokenizer per table, and `tokenchars '-'` would hide `timer` in `drgnx-timer--fire` from the `body`
column. So the `symbols` column holds names encoded by `encode_symbol`, which maps each ASCII punctuation character to a
private-use character (a token character in `unicode61`): a whole name matches only the whole name, and `body`
still splits it. Queries encode the same way.

### The vector cache

`hrafn::VectorCache` (`cache.rs`) holds the vectors of one embedding fingerprint for the whole machine:
`<state>/vectors/<fingerprint-hex16>.db`, one SQLite file per fingerprint, mode 0600, WAL. A key is of its text alone,
so one vector serves every repo, clone, branch and worktree that has the text.

| Table | Holds |
|---|---|
| `chunk_vec`, `path_vec` | one quantized vector per key (`key, bits, vec, scale, last_used`): the sign bits, then the int8 values, and their scale (`urdr::graph::search::vec::quantize`) |
| `meta` `centre` | the mean of the first 256 chunk vectors written (`cache::CENTRE_SAMPLE`), made once per fingerprint: every sign bit, stored or queried, is taken around it (`cache::quantize_around`), and a row that arrives in another source's stored form has its bits taken again from its int8 values. `query::nearest` reads it with the signs and reads the signs again when it changes |
| `holder` | the repo stores that hold keys: `id` (the store file's stem), the checkout `root`, `live`, `last_refresh` (ms) |
| `held` | `(holder, kind, key)`: which holder holds which key |
| `meta` | `urdr`'s table, with `fingerprint` (all 64 hex characters) and its `record` |

- **The file is its fingerprint's.** Opening a file whose `meta.fingerprint` is another one is refused
  (`StoreError::Mismatch`), by a writer and by a reader, before anything is written: two fingerprints with the same
  first 16 hex characters never share a file.
- **One writer.** `open_writer` takes an exclusive lock on `<db>.writer` (`File::try_lock`) and writes its PID there. A
  second writer, in this process or another, is refused with `StoreError::Busy` ("the cache is written by hub PID
  N"). Readers (`VectorCache::open`, and the repo stores, which attach the file read-only as `vc`) never wait on it.
- `put(kind, dims, rows)` checks every row's length against the fingerprint's dims before it writes anything, and
  quantizes; `put_quantized` writes rows already in the stored form (a vector pack's). `has` and `get` read by key.
- **`last_used` is a logical clock**: one more than the largest in the file, set by a write and by a holder's taking
  or dropping the key (see the collection, below).
- **Read through the repo store.** `CodeStore::attach_cache(path, f)` runs F on a reader's connection of the store with the cache
  attached read-only as `vc` (`file:…?mode=ro`; an attach is outside any transaction, so only reads attach), and
  `missing`, `lag` and the vector route attach the cache they are given themselves. The scan
  (`query::NEAREST_SQL`, `select key, vec from vc.chunk_vec`) reads the whole cache's sign bits and keeps the keys
  that are this store's own (`REPO_KEYS_SQL`), so another repo's vector is never a hit and never takes a place in
  the best `SCAN`; a vector of other dims has another length and is left out. The query memo's key includes
  the cache's version (`VectorCache::version`), so a commit of the cache's writer ends what a query keeps (the reference
  graphs, which read no vector, stay).
- **In the hub** (`search::caches`), `Caches::shared(state)` is the state's one set of caches in the process: `get(id)`
  opens a fingerprint's writer on first use, and the projects' tier 2 fills it (`missing(store, &cache, n)`, then
  `cache.put`); `search/query` picks the fingerprint (`prefer`) and passes its cache with the query's vector, and
  `search/status` counts, per open cache, the vectors of this project's keys. `eval run --state DIR` writes its own
  cache in `DIR/vectors/`, under a fingerprint of the source's name and dims.
- **Holders (MP-21).** A cache's first open in the hub registers every repo store of the state (`<state>/code/*.db`,
  by stem) as a live holder with no root, so a closed project's keys are kept before it next refreshes. After each
  refresh, and when tier 2 first uses a fingerprint, `hrafn::hold(store, cache, root, now)` reports the store's live
  key set (the distinct keys of its chunks that want vectors, and its `path_key` keys) as the diff against the cache's
  `held` rows for it; the holder is live again, with its root and `last_refresh`. `release_gone(now, TREE_IDLE)` makes
  a holder not live when its root is no folder and it has not refreshed for 14 days; a registered holder with no root
  yet is never released.
- **The collection (MP-7).** `collect(cap)` keeps every key a live holder holds; of the rest, both kinds together, the
  most recently used are kept while their bytes (32 for the key and the stored vector's) fit the cap, and the others
  go. The cap is `drgnx-search-cache-cap`, or `default_cap(live_bytes)`: twice the bytes live holders hold, at least
  1 GiB. The hub sweeps at most once an hour (`CACHE_SWEEP`), from the projects' tree sweep: gone holders released,
  then each open cache collected.

### Vector packs

A **vector pack** (`hrafn::vector_pack`, written by `drgnx search export`, read by `search import`) is an index's
vectors as one file, for a machine that has the code and not the GPU hours: build on the desktop, import on the laptop.
(Not a language pack: those are `packs.md`.)

> **A vector pack is source-equivalent.** Vectors leak content: inversion attacks recover most short inputs (Vec2Text
> 92% exact on 32-token inputs; defences unreliable). A vector pack is treated as source-equivalent: this file can
> recreate the code's text. Share it only where you would share the code. `search export` prints this before the path.

- **Format (`PACK_FORMAT` = 1).** A SQLite file of two tables, nothing else. `meta(key, value)` is the header: `format`,
  `record` (the fingerprint's record as JSON; the importer derives the fingerprint from it), `created_at`,
  `tool_version`, and optionally `repo_url` and `commit` (for display only). `vec(kind, key, bits, vec, scale)` holds
  one row per chunk (kind 0) or path (kind 1) vector, in the form the cache stores it. **No path, no chunk text, no file
  list**: a key is a hash.
- **Content-addressed.** Rows are written in key order in one transaction with a fixed page size and no journal, so the
  same header and rows are the same bytes; `write_pack` returns the file's sha256, and the default file name is its first
  16 hex characters (`<repo>/.drgnx/packs/<sha16>.vpack`). The time is in the header, so two exports at different
  seconds are two packs.
- **Strict reading.** `read_pack` refuses a file that is not a pack, a format other than 1, and any table, view,
  trigger, column or header field the format does not define.
- **Export** (`search/export {root, out?, branch?, all_trees?}`): the keys the folder's tree sees (the base's content
  and a worktree's own files over it; `branch` names another indexed checkout's tree, `all_trees` every tree of the
  repo's store), with the vectors the caches have for them, from the fingerprint that covers most of them. A pack goes
  inside the repo (`.drgnx/packs/`) unless the user gives `out`; nothing publishes it. The answer is `{path, sha256,
  keys, warning}`.
- **Import** (`search/import {file, root?, keep_all?}`) runs in the hub, the only writer of the caches.
  - It refuses a fingerprint no source or engine of this machine can make query vectors for (the servers that answer
    and the built-in model), since its vectors would never be searched; `keep_all` takes it anyway.
  - **Proof of possession (after Cursor §15 [P1]).** It keeps only the keys a repo store here references. Every open
    project's store, and every other store file under `<state>/code/` (opened for the purpose: a closed repo still
    counts, MP-21), first reports its live key set to the cache (`hrafn::hold`); a pack key is written only when a live
    holder holds it. A pack cannot add vectors for code the importer does not have; with no repo here the answer is "0
    of N keys kept: no repo here references them".
  - `keep_all` keeps the whole pack, for a repo opened later. The answer counts `{keys_in_pack, kept,
    skipped_unreferenced, already_had}`; a second import of one pack keeps nothing and says `already_had`.
  - Every row is checked to be the fingerprint's size (sign bits plus one int8 per dimension) before it is written.
- Signatures, automatic fetching and OCI distribution are not built (spec §12A): a pack is a file the user passes.

### The file list and coverage

`files::list(root, git, config, allow)` is the one place a path enters the index. Git sits behind the `Git` trait
(`GitCli` runs the `git` executable; `blobs` hashes the working tree with `hash-object --stdin-paths`, so an
uncommitted edit changes the blob), file bytes are read through `eitri` (a link, FIFO, missing or over-1-MiB file is
skipped), and `allow` is the hub's deny-list check on the relative path. A path is listed unless:

- a component starts with a dot, or the basename looks like a key, certificate, secret or credential file;
- it is inside a nested repository (an untracked clone or a submodule);
- it has a NUL byte in its first 8,000 bytes or is over 1 MiB;
- the rules leave it out (below), or `search.off` is set;
- `.gitattributes` marks it `linguist-generated` or `linguist-vendored` (an ignore by default, not a mark).

**Three layers of rules** (`hrafn::rules`), later wins:

1. the built-in defaults;
2. the repo's committed `.drgnx/search.toml`, so the team and CI index the same set;
3. `search.rules`: the lines of the repository's `.drgnx/settings.toml`, then the user's
   ([a repository's file](standards/settings.md#a-repositorys-file)).

Each layer has three lists in gitignore syntax: `include` (when a layer has one, only matching paths are indexed; the
latest layer with one decides), `ignore` (not indexed at all) and `no-embed` (listed, in keyword and symbol search, with
its chunks written `embed = 0`, so `missing()` never offers them). A `!` line takes a path back; within a layer the last
matching line wins; `#` starts a comment; a leading or inner `/` anchors a line to the root, otherwise it matches at
any depth; a trailing `/` names a directory. The fixed refusals (dot paths, secret-looking names, nested
repositories, the hub's deny-list) are no layer's to lift. `drgnx search why ROOT PATH` (`search/why`) names the
layer, list and rule that decided a file.

The defaults' `ignore` list, verbatim (`builtin_rules`):

```
**/fuzz/corpus/**  **/*fuzz*/corpus/**
*.snap  **/golden/**  **/snapshots/**
*.png  *.jpg  *.jpeg  *.gif  *.webp  *.bmp  *.tiff  *.ico  *.icns  *.svg
recordings/**
LICENSE*  COPYING*  LICENSES/**  THIRD_PARTY*
*.lock  package-lock.json  pnpm-lock.yaml  *.min.js  *.min.css
vendor/**  third_party/**
```

**What gets indexed: `.drgnx/search.toml`.** Three keys, each a list of strings; the file is at most 64 KiB:

```toml
# keep generated bindings out, and the vendored copy of a library
ignore = ["src/bindings/**", "!vendor/our-fork/**"]
# keyword and symbol search find these, but they get no vectors
no-embed = ["*.json", "data/**"]
# only these (omit the key to index everything the other lists allow)
# include = ["src/**", "docs/**"]
```

The file is read at every listing, not when the project opens: an edit takes effect at the next refresh, with no
reopen, and a file a new line ignores loses its rows. A rule that moves a file between `index` and `no-embed` writes its
chunks again with the new flag. A file that is there but cannot be read (a directory, a link, empty, not TOML, a key
that is none of the three, over 64 KiB) is an error that stops the listing, never the defaults. Each file gets a class
(`code`, `test`, `docs`) and a language, from its extension, or from a `#!` line when it has none. A file is marked
`generated` (listed, not dropped) by "generated" or "DO NOT EDIT" in its first five lines, or by a name like
`*-autoloads.el` or `loaddefs.el`.

`files::list_with(…, &mut Snapshot)` is the same listing, reusing what the last one read: per path, the file's status
when it was read (device, inode, size, modification and status-change times, through `eitri::stat_in` on the parent
directory, opened once per directory beneath the root; it follows no link) and what the read gave. A file whose status is as it was is neither read nor hashed again; one
modified less than 2 s before a listing began is read again by the next (a write later in the same timestamp tick would
leave its status as it was), and a change to any `.gitattributes` reads everything again (its attributes and clean
filters go into every blob). The paths, the rules, the nested repositories and `.gitattributes`' marks are asked anew
every time. The project keeps one snapshot for its base, so a query in a project without watches lists in about the
cost of `ls-files`, a `stat` per file and `check-attr` (at 25,000 files 266 ms, from 834 ms when every file went
through `hash-object`).

`coverage(listed, chunks_per_file)` reports a class with files but no chunks, and any non-empty file with no chunk.
`search/status` has these lines in `coverage_errors`. When the files cannot be listed, its one line says that the coverage
is not known: the status still answers, and an empty list always means that the coverage is complete.

### The git door per tree

Each checkout Hrafn indexes reaches git through a `TreeGit` door (`hrafn::door`): `head` (the commit and the branch
HEAD names), `tree_diff(a, b)` (no rename detection: a rename is a deletion and an addition), `stat_status` (tracked
paths that may differ from HEAD, and untracked files under the standard excludes), `ls_tree(commit)`, `blobs(paths)`
and `filtered(paths)` (the paths whose `.gitattributes` or `core.autocrlf` name a conversion: `filter`, `text`, `eol`,
`ident`, `working-tree-encoding`). Gitlinks (submodule entries) are never reported. `as_git` gives the same door as
the file list's `Git`, so the full listing runs on it too.

`DoorKind::for_tree(touched)` picks the door, and `door(kind)` builds it; the kind is stored with the tree (`cli`,
`gix`).

- **`GitCli`** (user trees) runs the `git` executable. Its blobs come from `hash-object` with the repository's
  filters, as the base's do, so they are never uncertain.
- **`GixDoor`** (trees a sandboxed agent has worked in) is in-process and read-only, on `gix` (pinned exactly, with
  only the `sha1`, `index` and `dirwalk` features). It opens the repository isolated (its own config only: no
  environment, no global or system config, never the git binary), reads refs, the index, trees and attributes, and
  hashes the raw bytes (equal to `git hash-object --no-filters`; a link's blob is its target). It runs no filter
  driver, hook or fsmonitor, never opens a submodule and writes nothing, not even the index. Its status is stat-only:
  an index entry whose stat differs from `lstat`, or is racy, is reported as possibly dirty and costs one read later.
  A blob whose path `filtered` names is marked `uncertain`, so the overlay writes its row rather than trusting a raw
  hash against a filtered one. Files are read beneath the tree's root with no link followed (`eitri`). `history` and
  `show` (the eval's) are not served. A user-wide `core.excludesFile` or `core.attributesFile` is not read; the
  errors that leaves are false differences (an extra untracked file, an extra row), never missed ones.

### Chunks and symbols

`chunk::chunk_file(path, lang, generated, text, budget)` returns the file's chunks and symbols. A file's chunks put
together give back the file, byte for byte (offsets are bytes). The budget is 1,800 non-whitespace characters
(`BUDGET`). A chunk's `line_start` is the line of its first
non-blank character (chunks are cut on the previous chunk's last newline, so the byte offset alone would name the line
before), which is where a hit opens and what `reanchor` compares against. Version 2 is that rule; version 3 took the
path out of the embedded text. An index made by an older version is chunked again at the next refresh, whether or not a
file changed; a chunk is embedded again only when its text changed (the key is of the text and
`EMBED_TEXT_VERSION`, 3, not of the chunker version).

`chunk::chunk_file_refs` also returns the file's references (`chunk::Ref`: a name, how often, its first 8 lines),
from the same parse, which tier 1 and the overlay write to `ref`. Tree-sitter languages run a tags query and keep the
`@reference.*` matches' `@name`: the grammar crate's own query for Rust, Python, JavaScript, Go and Java (calls, macros,
`impl` targets, `new`, types where the query has them), TypeScript's with calls added, and our own for C (calls) and
shell (commands), and Emacs Lisp's pack takes every symbol but keywords, `&` markers, `nil` and the special forms.
Org, Markdown and text have none; one-character names are dropped.
`hrafn::refs::references(store, view, name)` reads a name's users in a view.

`PARSE_VERSION` covers what a parse derives besides the chunks (a symbol's lines and signature, the languages parsed;
1: lines and signatures, 2: Python, JavaScript, TypeScript and TSX, 3: Go and Java, 4: JavaScript callbacks' cuts, 5: test files by directory only, 6: nested cuts, 7: references). A parse version that moves chunk
boundaries needs no `CHUNKER_VERSION` bump: the files are chunked again, and only a chunk whose text changed has a new
key and is embedded again.
When the store's `parse_version` is older, the next refresh parses every file again as for a new chunker, but the
chunks' keys do not change, so no vector is embedded again; worktrees re-seed lazily. `tests/chunk_golden.rs` pins the
chunks and symbols of Rust, C, shell, Lisp, Org and Markdown as the chunker made them before version 1: a change there
would re-embed every project.

`symbols::find(store, view, Find)` answers where names are defined (exact; prefix and contains ignoring case;
a regular expression over the distinct names; `auto` tries them in that order and says which matched), filtered by
kind, path glob and scope, code before docs before tests. `symbols::outline(store, view, path)` lists a file's
definitions in order with their nesting depth. Both read the index only, through the view's visibility, so an excluded
file is never in an answer; a file the view does not hold is `NotIndexed`.

**The reference graph** (`graph.rs`) is Aider's repo map, by name. Its nodes are a view's files. A file passes its rank
to each other file that defines a name it references (`ref` joined with `symbol` on the name, both through the view),
weighted `sqrt(n)` × 10 for a name the request gives, × 10 for a compound name (snake, kebab or camel case) of 8
characters or more, × 0.1 for a `_`-private name and × 0.1 for a name defined in more than 5 files; a file's own names
pass nothing to itself. The graph is file → name → file: a file holds its names with their weights, and a name holds its
defining files, so a name that `u` files use and `d` files define costs `u + d` entries, not `u × d`. PageRank runs with
damping 0.85 until the L1 change is under 1e-6 (at most 100 iterations); the teleport and the dangling files' mass go by
the personalisation vector, uniform or the focus files. Two ranks are compared as whole numbers of 1e-12 steps, then by
path. Scope `code` masks tests and docs out of the walk. The graph and its unpersonalised ranks are kept in the memo
until the store changes: each commit frees them (`urdr::Handle::on_commit`). They stay within 16 MiB (by an estimate of
each graph's size; the least recently used view's graph goes first). A graph larger than that is for the question that
built it and is not kept, so a repository of that size builds it for each question. It is built in one pass over `file`,
`symbol` and `ref`.

`map::repo_map(store, view, MapAsk)` ranks definitions `(file, name)` by splitting each file's rank over its references
(a name the request gives × 10), leaves the focus files out, groups the rest by file in rank order and renders each
definition's signature with its line (`  12│ fn …`), nested members indented and `⋮` between rows that are not
neighbours in the file. It keeps the most definitions whose text fits the budget, by binary search on the estimate
`ceil(chars / 4)`; the last line gives the counts and the estimate. `map::usages(store, view, name, scope, k)` gives the
name's exact definitions, then the view's `ref` rows for it without the lines inside the name's own definitions in that
file, each under the innermost definition holding its first line, ranked by the file's rank × `ln(1 + n)`, tests after
code. The ranking reads the name's `(path, blob, n)` on `ref_name` alone and keeps the pairs the view's cached graph
holds (no join of `file`); the lines are read for the files that define the name and for the K kept only (a name used
in 22,000 files: 6.4 ms, from 64 ms). It is by name only: same-named things in other scopes show up too.

Every chunker below, Emacs Lisp's too, runs on its pack's grammar and `queries/chunks.scm` (`chunk/engine.rs`; the
pack is `packs/elisp`). The units are the top-level forms, each with the comments right above it, and the stretches
between them. Adjacent units merge greedily up to the budget. A form over the budget is cut into windows; every part's
header repeats the signature, the first docstring line and "part i/n". The header (defined symbols and kinds) is in
`embed_text` and the FTS `symbols` column, never in `body`; the path is only in the FTS `path` column (it has a vector
of its own, below), and a chunk with no header lines embeds a newline and its body. A generated file gets
`embed = false`.

The pack's `chunks.scm` names what a top-level form defines: `defun`, `defsubst`, `defmacro`, `defvar` and `defconst`
(the grammar reads them as nodes of their own), and by the first symbol of a list `defcustom`, `cl-defun`, `cl-defmacro`,
`defvar-local`, `defface`, `defgroup`, `defvar-keymap`, `defalias`, `define-obsolete-function-alias`, `define-error`,
`cl-defgeneric`, `cl-defmethod`, `cl-defstruct`, `define-minor-mode` and `define-derived-mode`. A symbol that a form
makes only by convention (a struct's constructor and accessors, a mode's `-hook` and `-map`) is not one; a name another
project's macro defines is not either. The grammar loads from the pack job's build (`drgnx packs install elisp`);
without it an `.el` file reads as text. Project code is read, never evaluated.

Rust, C and shell (`tree-sitter-rust` 0.24, `tree-sitter-c` 0.24, `tree-sitter-bash` 0.25, all ABI 15) use the same
pipeline over their top-level items. Definitions are `function_item`, `impl_item`, `struct_item`, `enum_item`,
`trait_item`, `mod_item` and `macro_definition` (and type, const, static and union items) in Rust, with the
methods of an `impl`, trait or module as symbols of their own; `function_definition`, the struct, union and enum
specifiers, typedefs and `#define`s in C; `function_definition` in shell. The comment lines directly above an item
(`///`, `//`, `#`) are its docstring. An oversized item is cut before the members of its body; a member that is over
the budget itself, or that does not begin a line (Go's `statement_list`, a body whose `{` sits on the header's line),
is cut before the forms nested in it, as deep as it takes, so a 2,000-line function becomes parts within the budget,
each with the function's header.

Python, JavaScript, TypeScript and TSX (`tree-sitter-python` 0.25, `tree-sitter-javascript` 0.25,
`tree-sitter-typescript` 0.23 for both TypeScript grammars; MIT) use the same pipeline. Their wrappers are looked
through: `export` (and `export default`), Python decorators (the symbol spans them) and a TypeScript `namespace`
statement. Python defines functions and classes, with a class's functions as methods; its docstring is the string its
body starts with, else the `#` lines above. JavaScript and TypeScript define function declarations, classes (abstract
ones too) with their methods, a `const`/`let`/`var` whose value is an arrow function or a function expression, and in
TypeScript interfaces, type aliases, enums and namespaces (whose declarations are members); the doc is a `/** … */`
comment directly above, else the `//` lines. Files: `.py .pyi`, `.js .mjs .cjs .jsx`, `.ts .mts .cts`, `.tsx`, and
extensionless files whose `#!` line runs `python…` or `node`. Their tests are known by directory (`test/`, `tests/`)
only: a `*.test.ts` or `*_test.go` beside the code is code, so search does not demote it. A member without a doc of its own takes its class's, as a Rust method takes its
`impl`'s. A signature is cut at the body's `{`: the first outside parentheses and brackets, so a destructured
parameter stays in it. A JavaScript or TypeScript statement over the budget with no body of its own (a test file's
`describe("…", function () { it(…) … })`) is cut before the statements of its last callback's body.

Go and Java (`tree-sitter-go` 0.25, `tree-sitter-java` 0.23; MIT) too. Go defines functions, methods (the receiver
is in the signature; a method is top-level, so it has no container), types (`struct`, `interface`, other types and
aliases) and top-level constants and variables; a declaration of several specs (`var ( … )`) gives each its own span;
the doc is the `//` lines above. Java defines classes, interfaces (annotation types too), enums and records, with their
methods, constructors and nested types as members; the doc is the `/** … */` comment above (annotations are inside
the declaration, so the comment sits above them). Files: `.go`, `.java`.

Org and Markdown chunk by the heading tree (`chunk/outline.rs`): a chunk's header is its outline path (`A > B`), a
heading with nothing under it joins the next one, source blocks and fences stay whole under the budget, property
drawers and logbooks are left out of `embed_text` (the FTS body keeps them), and a table over the budget splits by
rows with its header rows repeated in `embed_text`. Plain text is line windows under the budget, with no symbols
(`chunk/text.rs`); a line over the budget is cut inside.

The test fixtures' form spans come from the Emacs reader: `tests/fixtures/elisp/gen.el` writes `NAME.forms.json` for
each `NAME.el` next to it (run it once in an Emacs 31 container, `emacs --batch -Q -l …/gen.el`), and the test holds
the pack's symbol spans to them.

### The snapshot, the one admission and exact search

One engine for every mode, over one snapshot:

- **The snapshot owner** (`hrafn::snapshot`). `CodeStore::apply(Vec<Change>)` is the one writer of the corpus
  tables (`file`, `tree`, `chunk`, `symbol`, `ref`, `path_key`, their FTS tables) and the index's meta keys; a test
  reads the crate's sources for any other statement that writes them. A batch that changes what a view holds moves
  the store's `epoch` (meta, in the same transaction; durable, only up, a reset included). `CodeStore::snapshot(view)`
  is the view's `path → blob` map at one epoch, and `symbols`, `outline` and the exact scan name the epoch and blob
  they read. The meta row `instance` is a UUID made with the store and again by a reset: a reader's cursor is
  `(store, instance, epoch)`.
- **A change of the schema** (`hrafn::schema`) moves `SCHEMA_VERSION` up. A small one is a step of `SCHEMA_CHAIN`, so the store
  stays. A store that no step reaches, or that a newer program made, is made again empty, and the next pass fills it from the
  tree; the vectors are in a file of their own and stay.
- **The one admission** (`Rules::admit`, `files::visible_name`). The listing keeps a row for every readable file the
  rules do not leave out, parsed or not: a dot path, a secret-looking name, a file `.gitattributes` marks generated
  or vendored, a binary one (a NUL in its first 8000 bytes) and one over 1 MiB are listed by their blob alone
  (`file.parsed = 0`: no chunks, symbols or references), for the exact modes. Visibility is per caller and per query:
  a dot path and a gitignored file need `include_ignored`; a secret-looking name is never shown to an agent, and to
  the user only with `include_ignored`. The wire's `search/query` is always an agent's admission. The gitignored files
  pass the admission's refusal too (`hrafn::files::ignored_admitted`, `Rules::out_whatever`): one on the hub's
  deny-list, inside a nested repository or with a newline in its name never answers, whatever the query asks.
  `QueryAnswer::left_out` says what was not read (`rules`, `ignored`), and only for an answer with no results or a file
  that `include` names (`hrafn::files::left_out`, `muninn` `methods/left_out.rs`): git lists the files at that moment,
  so nothing is stored that can go stale, and a private file is out before anything is counted. A normal answer runs
  no part of it.
- **Exact search** (`hrafn::exact`). `scan(snapshot, root, door, allow, query)` runs `grep-regex` and `grep-searcher` over
  the visible files of one snapshot (and the gitignored ones with `include_ignored`), in path order. A file's bytes
  count only when their git blob id is the snapshot's; the door is asked once for the others (git's conversions), and
  a file whose blob still differs is `moved`, not searched. Case is smart by default, `word` and multi-line matches
  are asked for; a binary file is skipped and said. The answer is `complete` only when every visible file was searched
  to its end and no limit (10 000) cut it. `edit_set` turns an answer into `(path, blob, range, captures, new_text)`
  (`$1`, `${name}`, `$$` expanded), and `check` names the files a newer snapshot holds at another blob, or not at all.
- **The n-gram index** (`hrafn::ngram`; one-engine design §3 Layer 1, §3a.4, §3a.9). It only narrows which files the scan
  reads: `exact::scan_with` takes the candidates of `CodeStore::snapshot_narrowed(view, need)` (the snapshot and the
  candidates in one read of the store), and the answer is the one `scan` gives. A *gram* is a substring of 3 to 10
  bytes whose two edge byte pairs both weigh more than every pair inside (`pair_weight`, table version
  `WEIGHTS_VERSION`; the test looks at the gram alone, so a gram selected in a literal is selected in every text that
  holds it); texts are indexed by all their grams (`build_all`), a literal is covered by the fewest (`covering`).
  Grams are over ASCII-folded UTF-8, keyed by a 32-bit FNV-1a hash, so one index serves both cases; a blob holding the
  Kelvin sign or the long s is `wild` and a candidate of every `Need::Folded` (a case-insensitive reading, or a
  case-insensitive group of a regex). `need_of_text` takes the literal runs a regex's every match holds (alternations
  are `Or`, `x*` and classes are nothing); `need_of_pattern` takes a structural pattern's `Pattern::literals()`. Storage
  is `ngram_seg`, `ngram_blob`, `ngram_post` and `ngram_fresh` (schema 18; `docs/develop/hrafn-index.md`), written by the one
  writer in that batch's transaction (`Content.grams`), merged by level (`Change::MergeNgrams`, fan-out 8, blobs no
  row names dropped). A blob with no grams (`Entry.indexed` false: written by a path that gives none, or not parsed)
  is always read; more than 30 % of the indexed blobs qualifying returns no candidates, and the scan reads every file.
  A new weight table moves the schema version, and the store is rebuilt.
- **The speed benchmarks** (`crates/hub/hrafn/tests/speed.rs`: `exact_speed_tree`, `exact_speed_chromium`). They time
  the exact search against the design's budgets on a synthetic tree of 4,000 and of 400,000 files. They are benchmarks,
  not rows of the timing lane: `#[ignore = "timing: …"]`, absent from `test/timing-rust.txt`, run only on request, alone
  on the pinned island of the desktop (they read real time, so the user says when):
  `perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo test --release -p hrafn --test it -- --ignored --nocapture --test-threads 1 speed::`
  (or one row by its name). A row takes every figure, prints each (a missed budget as a `MISSED:` line) and asserts
  once at its end, so one run reads them all. The first hit's time is also taken apart: the snapshot taken, the
  candidate lookup (the segments, each gram's postings with its rows, bytes and ids in the order read, the
  intersections, the `count(*)`, the names), and the scan (the walk of the snapshot's files, the candidate files' reads,
  the whole `scan_with`).
  Two benchmarks of the agent ids run the same way, only on request:
  `ten_thousand_agents_are_searched_in_five_ms` (the search for an agent's record among 10,000, at most 5 ms) and
  `the_hook_adds_little_to_a_drgnx_call` (what the mark adds to the hook of a drgnx call, over 200 pairs of runs: at
  most 5 ms in the median and 20 ms at 95 %). Each prints its figures in a `MEASURE` line:
  `cargo test --release -p norn --lib ten_thousand_agents_are_searched_in_five_ms -- --ignored --nocapture` and
  `cargo test --release -p ratatoskr --features test-hooks --test it -- --ignored --nocapture --test-threads 1 the_hook_adds_little_to_a_drgnx_call`.
- **The planner** (`search/query`'s `mode`): `text`, `regex` and `pattern` (with `lang`) answer the exact group alone;
  `auto` and `name` (the text as a whole word) put it before the ranked hits; `meaning` is the ranked hits alone. Every
  answer has `epoch` and `complete` (never while a worktree seeds: the base answered), `exact` and `moved`.
  `search/usages` pages with `cursor` (`<epoch>:<offset>`, from the page's `next`); a cursor of an older epoch is
  refused (`invalid-params`, `cursor`).

### Structural search

`hrafn::structural` matches a code pattern with metavariables (ast-grep's syntax) in a file's syntax tree, for the
Search view's Pattern toggle. The engine is `ast-grep-core` (pinned exactly, its one feature `tree-sitter`), fed
Hrafn's own grammars through its `Language` trait: `Grammar::of(Lang)` gives each grammar and the character a
metavariable's `$` becomes before the pattern is parsed (`µ` where `$` cannot start a name: Rust, C, C++, shell, Python,
Go). The engine stays behind the module, so a bump or a swap touches nothing else.

- `Pattern::new(lang, pattern, rewrite)` parses the pattern once per language. An error node inside the pattern's own
  node refuses it with the language and the column (`pattern is not valid Rust at col 14`); the error node a grammar
  wraps a lone expression in at a file's top level does not.
- `Pattern::find(bytes)` gives the outermost matches: bytes, line and column (characters) of the start and end, each
  named metavariable's text, and the rewrite template's expansion. Bytes that are not UTF-8 are skipped with a reason.
- `Pattern::literals()` lists the pattern's names that are not metavariables (identifiers, symbols; never strings or
  numbers, which can be written several ways). A file that matches holds every one, so the view read only the files
  holding the longest (its search was `hrafn::grep`, which `hrafn::exact` replaces: `view/REPLACED.md`). The golden
  test `the_pre_filter_never_drops_a_match` holds that over a corpus per language. `search/query`'s `pattern` mode
  runs it through `hrafn::exact::scan_pattern` (below).

The hub's side is `view/search/pattern.rs`: `FindQuery::Pattern {pattern, lang?}` runs on the search's thread over
Text's files (scopes and globs apply), and each match carries a `Span` mark (lines past its first, its metavariables)
that its row draws as `+N lines` and a hover.

### The history index

`muninn::search::history` indexes a project's commits beside its file index (Hrafn redesign §11B). Its tables are
`<state>/history/<id>.db` (0600, the project's id), never under `code/`, whose files the caches open as repo stores.

- **Reading** (`read.rs`): only through the trusted git (`draugr::git`, read only). The refs are the local branches and
  tags (a tag at its commit). A read takes `rev-list --ignore-missing NEW --not TIPS`, where TIPS are the refs as the last
  complete read left them, skips shas it has, and reads 100 commits per `git log --no-walk=unsorted --cc -p --root
  --find-renames -l20000`. A merge's file list is its diff against its first parent (`diff-tree --name-status`); its
  hunks are `--cc`'s, the conflict resolution only. A hunk keeps its changed lines (`+`/`-` prefixed), 40 per row, and
  each row goes through the chunker's one splitter (`hrafn::chunk::split_text`, the chunk budget of 1,800 non-whitespace
  characters): a long line (a minified file, a data blob) is cut into rows under it, so no text reaches an embedder
  over the model's tokens. A message over the budget is embedded as its first piece; the store and the keyword route
  keep it whole. History store version 2 reads the history again from nothing (the rows of version 1 were not split).
- **The rules** (`Filter`): §11's layers as the checkout has them now. A file the built-in layer refuses or ignores
  (locks, vendored and minified files, images, dot paths, secret-like names, nested repositories, the deny-list) is
  listed with treat `names` and no hunks; one the repo's or user's layer ignores, or any layer marks `no-embed`, is
  `keyword` (FTS rows, no vectors); the rest `embed`. A commit of more than 200 files keeps its whole list and the hunks
  of its first 50 files (`cut`).
- **Keys** (MP-29): a message's vector is keyed by the sha256 of "subject, blank line, body" (its first piece when over
  the budget), a hunk row's by that of its
  text without the path, so a cherry-pick or the same change elsewhere reuses one vector. Every key is held in each
  model's cache under holder `history:<id>` (`VectorCache::held` gives what it last reported, so a hold sends the diff),
  and `Caches::get` registers every history file's holder like the repo stores'.
- **Rewrites**: when the tips moved, the commits they no longer reach get `gone_since`; one gone 14 days drops with its
  rows, and the keys no other commit uses are reported (`SyncReport::removed_keys`) for the caches' sweep.
- **Symbols** (`symbols.rs`): for each changed file of a commit that is not a merge, the file chunker's definitions of
  its text before (the old path's, for a rename) and after; a name is `added`, `removed`, or `changed` when an added line
  falls in its new range or a removed one in its old.
- **Vector work** (`hrafn::work`): one piece of code for the files and the history. An owner (`Needs`) says which keys a
  cache lacks, counts them, and keeps the refused ones (`key_state`); a `Cursor` walks it a window at a time and `end`
  proves that nothing is left. Missing work is calculated (needed keys, minus vectors, minus refusals) and never stored.
  The history's needed keys are its messages only; a hunk gets no new vector, and one that exists stays held.
- **Tier 2**: after a file pass that filled nothing and was not held, `history_pass` steps each of the same slots (the
  same chains, backoffs and gates: battery and load hold the local sources, the disk floor and the user's pause hold
  all) over the messages, newest commit first, with the slot's history cursor; a wake looks for missing messages too.
  A project whose history file exists opens it when tier 2 starts, so the fill goes on after a restart. With no source,
  `history_status` says why with the file index's own words (`RootState::why`).
  With `search.history-vectors` off (`Project::set_history_vectors`, read for each project with no reopen),
  `history_pass` and the look that ends `index now` leave the history out. `search/status` has `history`
  (`on`, `done`, `needed`, `refused`) for a project with a history file.
- **Questions** (`query.rs`): `search/commits` fuses by RRF (k = 60) a keyword route (FTS5 over messages and hunk rows),
  a vector route (the question's vector, from the first model that answers, against every message and the keyword route's
  hunks) and a path route (a word of four or more letters in a changed path), then narrows by `path` (through renames),
  `symbol` (its life), `author`, `since`/`until`, `ref` and `exact` (`git log -L :name:file`, at most 50). Each hit names
  its task, plan and session when work.db's graph has a `commit:<sha>` record (`history::graph::links`, read only).
  `search/commit` resolves a sha or a unique prefix of four or more. Both read the refs first (`Project::history_sync`).
  `History::changed_since` is the staleness checks' question. Every list in time order (by path, a symbol's life, the
  plain listing, `changed_since`) breaks a tie of one second by the commits' order: `store::depths` gives each commit its
  depth among the commits of its second (one more than its deepest parent there), so a commit comes before its parents
  newest first and after them oldest first, and only then by sha. Git dates to the second, so a script's or a rebase's
  commits often share one.
- **Packs** (MP-30): `search/export` with `history` adds every commit's `(sha, kind, key)` rows and their vectors;
  `search/import` keeps a row whose sha an open project's history has, and drops the others with the vectors only they
  use, even with `keep_all`.

### The embedder

Hrafn is the code search behind `search/*` and the MCP `search` tool. `hrafn-embed` holds its embedding side, in pure Rust
with no SQLite, no tree-sitter and no C, so the crate builds for `aarch64-linux-android`.

- **The model table (`models.rs`).** `MODELS` lists gte-modernbert-base, Granite small r2 (the default, `default_model()`: the
  eval on drgnx's own queries put it ahead overall, 0.312 against 0.271 MRR@10, and 2.7 times faster to embed; gte-modernbert-base stays
  selectable by id) and CodeRankEmbed, each at a pinned revision. A row names exactly four files with their sizes and sums:
  `model.safetensors`, `tokenizer.json`, `config.json` and `1_Pooling/config.json`. There is no ONNX file and no GGUF.
  `ModelConfig::read` takes the network's shape from the model's own `config.json`, so a model of the same family needs
  a table row and nothing else. All three pool on CLS.
- **The cache (`cache.rs`).** A model lives in `<root>/<id>-<revision[..12]>/`. `<file>.part` is a transfer in progress; a file
  under its real name has passed its sum. `state` is `Missing`, `Partial`, `Ready` or `Corrupt`, and `Ready` means every byte was
  hashed (about a second). `import` copies a model from a directory, for an air-gapped machine.
- **Weights and tokens.** `Weights` reads F16, BF16 and F32 tensors, drops the `model.` prefix, and gives a tensor as f32 or as
  f16 bytes, transposed on request. `Tokens` truncates at `max_tokens` (1,024), never pads, and applies the model's prefixes.

- **The embedder (`local.rs`).** `LocalEmbedder` is one interface over a private `Engine` trait, with one impl per path, so a
  different engine replaces an impl and nothing else. `embed_ids` takes one batch of at most `TOKEN_CAP` (4,096) tokens and
  returns unit vectors; it checks every id against the vocabulary before anything reaches an engine. `embed_docs` and
  `embed_query` are conveniences at a 2,048-token budget. Tokens are flat, with no padding: token t of the batch is row t,
  and the softmax is streamed, so no S × S matrix exists. Word embeddings are gathered on the CPU, so the table costs no
  VRAM and fits any adapter's largest binding.
- **The GPU path (`gpu/`).** ModernBERT's forward pass in WGSL on raw `wgpu`: `lineart`, `norm`, `rope`, `attn`, `glu` and `add`.
  Weights stay f16 where the adapter has `SHADER_F16`, with an f32 sum (`kernels-f16.wgsl`); otherwise f32, at about 0.7× the
  speed and 2× the weights' VRAM. Linear weights are always transposed. Sizes come from `ModelConfig`: the model's shape
  is written in front of `kernels.wgsl` as constants, because WGSL sizes a function's arrays with constants only, and a
  kernel's input and output widths are pipeline overrides. There is one submit per layer, each waited for, so
  there is a pause point between any two layers and no submit can run into a driver's watchdog (Forward's `worst_submit`
  reports the longest). A wait ends only on the device's own word: the work is done, or `wgpu` reports the device lost.
  It polls in 250 ms slices and reads the recorded fault after each one, and no clock decides a loss (a software adapter
  on a loaded machine is slow, not lost; a hung driver ends its own submit and reports it). The shaders run without `wgpu`'s bounds checks, which cost 14 to 29 % on the Radeon; `embed_ids`
  bounds every id and length, and `load` checks each weight's shape. `load` refuses an adapter whose limits don't fit a
  buffer. The device-lost callback, any
  uncaptured error, or the panic `wgpu` raises out of `poll` on a lost device all end in `EmbedFail::DeviceLost`, so the
  caller can take the CPU path. `libvulkan` is opened at run time, so a machine with no loader has no adapters.
- **The CPU path (`cpu/`).** The same forward pass in pure Rust, for machines with no usable GPU and for a lost device, and it
  must agree with the GPU path because vectors from both land in one index. `gemm` does the matmuls and the rest runs row by
  row, on a `rayon` pool of `threads` that the embedder owns. The non-linear kernels are built twice on x86-64, baseline and
  AVX2 + FMA, and chosen at run time; the build itself stays baseline. aarch64 uses baseline NEON, so `gemm` is built without
  its `f16` feature, whose kernels need FEAT_FP16 (an aarch64 build failed on them). No AVX-512: it ran slower
  here. `worst_submit` is zero on this path.
- **The fingerprint (`fingerprint.rs`).** A vector's identity is a `Fingerprint`, the sha256 of a canonical
  `FingerprintRecord`: the model id, the weights file's sha256 (a server's revision or digest when that is all it proves),
  the quantisation, the pooling (`Cls`, `Mean`, `Last`, `Unknown`), whether the vectors are normalised, the dims (after any
  cut), the token limit, the document prefix, the query template (`Instruct: {task}\nQuery:{query}`) and the embed-text
  version. `canonical()` is `FP_RECORD_VERSION` followed by those fields in that order, each length-prefixed; a test pins one
  record's hex, so a change of encoding is seen at once. The engine is not a field: llama.cpp on Vulkan or Metal, a TEI
  server and the built-in forward pass make vectors of one record that agree closely and are interchangeable. A search
  mixes only vectors of one fingerprint, and the `model` column of every stored vector is `Fingerprint::hex()` (64
  characters; `hex16()` names a file or a log line). `Identity` pairs a fingerprint and its record with a **label** for the
  screen (never a key). `builtin_record(spec, embed_text_version)` is a model-table row's record: CLS, normalised, the row's
  dims, token limit and prefixes, and its pinned `.safetensors` sum.

- **The download (`muninn/src/search/`).** `download` fetches exactly a table row's files into `<cache>/models`, from
  `drgnx-search-model-mirror` or the Hugging Face host at `{base}/{repo}/resolve/{revision}/{file}`, and only with a `Consent`
  whose model and bytes match; the consent is kept in `search.db` (`muninn/src/search/kept.rs`: a source store, so an
  update that makes `runtime.db` again never takes it; the first hub that opens `search.db` moves the old `kv` rows in).
- **The install (`muninn/src/search/install.rs`).** Each model's install is one `install` row of `search.db`
  (`Installing{started, run, by: download | import} | Installed{sha, assets} |
  Failed{Interrupted | Download | Import} | NotInstalled{FileGone{file}}`), and its one writer is
  `Installs::transition` (the pure `step`), under one lock per model. A `Start` while this run's install runs is
  refused (`Refused::Running`): a second download joins it (`started: false`), an import is refused (not-allowed). The
  run is the hub run's id, so the restart story (`at_start`, spawned by `configure`) fails only an earlier run's
  `Installing` (`Interrupted`) and is order-independent with a download begun before it. Every reader reads the row:
  `Search::builtin_ready`/`engine_ready` (`Installs::ready`) give a model only when its row is `Installed` and every
  file the row describes is there at its size; a missing one moves the row to `NotInstalled{FileGone}` through the
  same transition. `resolve` takes the row's installed engine assets, and the engine's key holds the row's version, so
  another install is another engine. `search/model-import {model, from}` (`drgnx search model import MODEL FROM`)
  goes through the same transition (`By::Import`): `install::place` checks each file's size and sum, then hard-links it
  (same filesystem) or copies and checks it again, and renames it whole; the engine's archives are placed and unpacked
  (`engine_install::import`). The download's progress (`have`, `total`) is the only state kept beside the row.
  `drgnx doctor` runs without the hub and still reads the engine's marker. The target of `resolve/` is a
  signed URL on another host, so redirects are followed by hand: at most 3, to https only (plain http only between loopback
  addresses, for a local mirror and the test host), with no credentials in the URL. Each file is written to `<file>.part`,
  verified and renamed. A failed run keeps its parts, and the next one asks `resolve/` again and resumes with `Range`. Nothing
  retries: `Offline` is reported once, and the hub tries again at its next start or on `search/model-download`. Proxies come
  from the environment, through `bifrost::upstream::Upstream::get`. `test-tiny` (test-hooks builds, `test/fixtures/test-tiny/`)
  is a model of no weights for the flows that need no inference. The download's stall limit runs on the hub's clock.
- **The engine's download (`engine_install.rs`, MP-20).** The local engine is two pinned downloads: the GGUF of
  `GGUF_MODELS` (Qwen3-Embedding-0.6B in Q8_0, from `Qwen/Qwen3-Embedding-0.6B-GGUF` at a pinned revision, into
  `<cache>/models/<id>/<file>`) and the llama.cpp release assets of `ENGINES` the machine's GPUs name (upstream's own
  build at one tag, by sha256 and size): CUDA for NVIDIA on Linux x64 (12.8 and 13.5, by the driver) and arm64 (13.5),
  each with its `cudart` archive; ROCm 10.0 for AMD on x64; Metal on macOS; Vulkan for Intel and for any GPU the vendor
  build cannot drive (its reason is kept). `search/engine_pick.rs` chooses (`vendor_picks`), `engine_setup::resolve`
  lists the installed assets' devices and plans the pool. `search/model-download` with `{model:
  "qwen3-embedding-0.6b-q8_0"}` takes one consent whose bytes are the sum of the GGUF and every asset's archive and runtime
  archive, keeps it in `search.db` (the `engine` consent) and fetches them: the GGUF from the model host (or the mirror),
  the assets from their pinned URLs by the same redirect rules. A consent with another number is refused with each
  file's bytes, the total and the exact command (`drgnx search download MODEL --consent-bytes N`); the CLI without
  `--consent-bytes` asks for that list. A wrong sum of an asset keeps its `.part` and says where (the next install
  fetches it over); the GGUF's is removed as a model file's is. The archives are unpacked into `<cache>/engines/<asset
  id>/bin.new` by the hub's own unpackers (zip, or tar with flate2; a CUDA runtime is a second folder beside the
  release's own, and both are on the engine's library path), which refuse an entry that is absolute or climbs out of the
  folder, a link that leaves it, a name twice and sizes past their limits. `llama-server` is made executable, the folder
  becomes `bin/`, the archives go, and only then is `.installed` written (the asset's sum), so a half install is never
  taken for one. Nothing is fetched on an idle path: the engine with no download is a source that is not there, and the
  chain goes on without it.

### The engine per GPU (MP-20, revised)

- **Vendor build.** NVIDIA runs CUDA (the newest build the driver runs: `EngineAsset::min_driver`), AMD runs ROCm on
  x64 when `/dev/kfd` exists and the card's gfx target (`/sys/class/kfd`) is on `ROCM_TARGETS`, macOS runs Metal, and
  Intel and every card the vendor build cannot drive run Vulkan, with the reason in `doctor`. Upstream's ROCm asset
  bundles no ROCm libraries: the machine needs ROCm 7.x (`doctor` names each missing library). An NVIDIA driver that
  is there but does not answer (`nvidia-smi` runs and fails, `smi_failure`: most often a driver updated without a
  reboot) keeps CUDA: the plan waits (`Plan::Wait`, its notes kept, `wait_text`) instead of dropping to Vulkan, and
  when another vendor's GPU runs meanwhile the wait is one of its notes.
- **Device.** The engine is started with `--device ID --split-mode none` (`ID` from its own `--list-devices`).
  `CUDA_VISIBLE_DEVICES`, `ROCR_VISIBLE_DEVICES` and `HIP_VISIBLE_DEVICES` are passed to it and also read by the
  vendor choice (`visible`). The default is the fastest GPU (memory, discrete over integrated, until rates are
  measured); `drgnx-search-gpus` adds more. The rates are kept in `<cache>/engines/pin.json` with a key of the device
  list, the driver and the engine tag: another key measures again.
- **Never the CPU, silently.** No usable GPU (a software rasteriser is none) gives `Plan::Wait`: the engine does not
  start, bulk indexing waits and `doctor` offers a pack or remote GPU, the CPU within a limit, or the CPU when idle
  (`drgnx-search-no-gpu`). On battery `search.battery-gpu` decides (`dgpu` by default): in `pause` the power moves no plan (the
  resolve plans as on AC) and only `Access` for `Purpose::Bulk` waits (`Snapshot.bulk_hold`, cause `OnBattery`; the
  charger moves the snapshot's version, no resolve); in `dgpu` the plan on battery is the plan on AC, so a power move resolves nothing; `igpu` re-resolves on a
  power move (`power_moves_plan`). Background embeds ask
  `Hub::engine_bulk`, queries `Hub::engine`.
- **Pool.** `engine_pool::EnginePool` holds one `LocalEngine` per member, hands each a share of a batch by its rate
  (`split_weighted`, a moving average of vectors per second), and moves a failed member's share to the others. A
  member is `Live` or `Down{reason, until}` (`MemberState`; `Member::fail` and `live_now` its one writer): a failed one
  gets no batch for `DOWN_FOR`, then gets batches again. One member failing alone is an error, and a text over the
  model's tokens is no member's failure (the pool answers with it, every member live). Its `max_batch` is one engine's
  batch per member. The engine's state has one owner, `engine_owner::EngineOwner`, with one writer, the pure
  `Core::transition`; it publishes a versioned `Snapshot` on a `watch`. States: `Off{why}`, `Resolving`, `Ready`,
  `Waiting{why, ends}`, `Refused`, `Stopped`; a wait carries a typed `WaitCause` (`Plan::Wait::cause`) and `WaitEnd`,
  the events that end it. Events: the inputs (consent, settings, power, install row; equal inputs are no event), a
  device change, the machine read, a resolve's end (by generation: an old result never changes the state, and a pool
  it made is stopped), `Ask`, the recheck, the pool's end, stop. Every event is one job of one `Ordered` owner, so
  one resolve runs at a time and concurrent first requests share one resolve and one pool. A resolve that picks the
  same devices keeps the pool and its engines (the power state is not the pool's key). `Search::access(…, purpose)`
  gives a reader its own `Access` (`Use`, `Wait`, `Refused`, `Off`, `Starting`, `Stopped`) made from the snapshot at
  its start, so two queries at the same time hold their own reasons and no shared field says why the engine is down.
  A failed device listing is the one wait with no event that ends it: it arms one one-shot recheck (30 s, then 5 min,
  then none), and an `Ask` after 5 s looks again (a check at ask time, not a timer). The machine is read again on a
  device event, never once for the hub's life. The host watch (`host_watch`, Linux) is one thread on the kernel's uevent
  netlink socket (group 1, the kernel's own messages) that waits in `poll` with a stop eventfd: a GPU driver module
  (`nvidia`, `amdgpu`, `i915`, `xe`, `nouveau`, …) that loads or unloads, a `drm_minor` card that comes, goes or resets
  (not a monitor's `HOTPLUG`, `CONNECTOR`, `PROPERTY` or `LEASE` change) is `Event::Devices`; a `power_supply` change is
  `Event::Power`, which re-resolves only when the power moved. The message is only a trigger: the owner reads the
  machine and the power again itself. macOS has no uevents; its watch (Metal's device observer, IOKit's power notice)
  is not built yet.
- **Limits.** `engine_limits`: CPU is `-t` and `cpu.max`, memory is `memory.max`, both through `systemd-run --user
  --scope` where the user manager runs (else the thread count alone, noted in `doctor`); VRAM is checked against the
  device's free memory and the ceiling before a start (`vram_check`) and after it (`vram_over`); the GPU busy cap rests
  the engine after each batch (`hrafn_embed::pace::rest_after`). The device's free memory is read natively
  (`engine_hold::free_native`: `nvidia-smi --query-gpu=memory.free` on CUDA, sysfs `mem_info_vram_total - _used` on
  AMD), `--list-devices` only where neither answers. One read of a device is in flight at a time
  (`engine_hold::reading`): callers that ask meanwhile take its answer, nothing is kept after it. On 2026-11-28 every
  request started its own `--list-devices` (about 118 MB, up to 20 s), each probe's memory read as another program's,
  the engine stayed held and the requests probed again: 87 probes, about 10 GB, when the kernel killed the session.

### The local engine

`search/engine.rs` (MP-8) runs llama.cpp's `llama-server` from the installed asset as a process the hub manages, the
way it runs the built-in model's worker: started by the first request that needs it, ended after `IDLE` (300 s, on the
hub's clock) without one, and started again, once, when it dies inside a request.

- **One owner.** Each `LocalEngine` has one task, its owner, started by its first request: it alone starts, ends,
  restarts and refuses the process, and it alone writes the state (`EngineState`, with `held` beside it in one watch).
  Requests are commands to it (`Embed`, `Check`, `Close`); questions go before the documents queued, and a document
  request is sent only while no question is in flight or waiting. A caller that gives up drops only its answer: the
  owner cancels that job's step, and no hold or counter is left behind. A start goes on when its caller goes, and a
  close during a start ends it at once.
- **The hold.** The owner looks at the device before each document batch (`look`): the spec's `hold` (another
  program at work on the GPU, `engine_hold::Probe`, one look at a time, a look begun after the ask shared), then the
  free memory against the start's baseline. The baseline is read at every start after the model loaded, and the
  engine's own memory is the drop of the free memory at its start (`engine_hold::Ours`): the free memory with every
  engine of ours counted back in, so neither our engines nor a restart of one reads as another program (the second
  clue of 2026-11-28: a baseline older than the engine's own 1,748 MiB). While held, the owner looks again every
  `HOLD_POLL`, at its own pace, not a request's.

- **The start.** Through `draugr`, in a process group of its own, with an allowlisted environment (`PATH`, `HOME`,
  `XDG_RUNTIME_DIR`, the locale, and the `VK_`, `MESA_`, `RADV_`, `__NV_`, `__GLX_` and `GGML_` variables) and the
  release's folder as `LD_LIBRARY_PATH`: `llama-server -m GGUF --embedding --pooling last -c CTX -b CTX -ub UB -ngl 999
  --host 127.0.0.1 --port 0 --no-webui`. The port is read from its log line (`… listening on http://127.0.0.1:PORT …`, or
  the older `… port: PORT …`), and the start waits for `/health` to answer 200 (its model loaded), at most 120 s.
- **Never cut.** A text's tokens are at most its bytes plus two (the end-of-text token that last-token pooling reads,
  and one spare). A text whose bound passes the fingerprint's 8,192 tokens is counted by the engine (`/tokenize`); one
  over the limit is an error to the caller, and no embeddings request goes out. The chunker keeps chunks under it.
- **Batches.** A request's texts go shortest first (`hrafn_embed::pace::by_length`), in batches of at most `ubatch`
  tokens (`Pacer::fixed`, the engine's own budget; the built-in engine keeps its stall-measured one). CTX is the
  spec's whole context (8,192) when the device's free memory and `search.vram-limit` allow it, so a longer request goes
  to the running engine: a start (process, model, self-check) cost 543 ms on an RX 7900 XTX against 22 ms for one
  text's embed, and made one edit's tier 2 take 622 ms (Hrafn Task 33). The need (`engine_limits::vram_need_mib`) is
  the weights, 300 MiB of runtime, 7/64 MiB a token of context (the KV cache) and 17/256 MiB a token of the physical
  batch (the compute buffer), as llama.cpp b12200 reported on an RTX 2060: about 1,970 MiB for the 0.6B model at
  8,192, so a 6 GB laptop card with 3.5 GB free takes the whole context. Without the memory, CTX is the longest text
  rounded up to 512 and a request that needs more starts the engine again with more. UB, the physical batch, is
  `engine::PHYSICAL_BATCH` (2,048 real tokens), at most CTX: at the whole context the first index of 277 chunks took
  13.9 s on the RX 7900 XTX against 7.6 s. The hub's `ubatch` (a request's budget) is `engine::DOC_REQUEST_TOKENS`,
  one physical batch, and it counts a token per byte, so a request holds fewer real tokens; a longer text is split
  over physical batches by llama.cpp (last-token pooling allows that). A question waits for at most the one request in
  flight, so it is one physical batch, not the whole context (four, which on a slow GPU can pass the question's one
  second). The first index costs about the same: 7.2 s on the RX 7900 XTX against 6.2 s at the whole context, 22.7 s
  against 23.5 s on an RTX 2060 Max-Q. Vectors come back in the caller's order, normalised.
- **Questions first.** The engine answers one request at a time, as one busy GPU does. Document requests (an index,
  tier 2, the entity vectors' pass) take turns, one in flight per engine, and none is sent while a question is being
  embedded, so a question waits for at most the one document request in flight. Its own request is answered within
  `engine::QUESTION_WAIT` (1 s, on the hub's clock) or is an error, and a question on a held device (below) is not
  sent: the search answers with its keyword, symbol and path lists, and the lag line names the engine. Before this a
  search on the user's hub timed out three times in a row (the start of the engine is not bounded by it: a start has
  its own wait, and with `keep-warm = always` it happens once).
- **The self-check.** After each start the engine embeds the reference text of
  `hrafn-embed/data/qwen3-embedding-0.6b.selfcheck.json` and compares it with the stored F16 reference vector
  (Transformers on the safetensors in float16 on the CPU, last-token pooling, normalised; the text is a typical chunk of
  drgnx's own tree, from `eval run --dump-chunks`, and the Q8_0 engine on an RX 7900 gives it 0.9994; a unit row checks
  the data reads and is a unit vector of the model's dims). Under a cosine of 0.99 the engine is refused: its
  process ends, it embeds nothing more, and the chain goes on without it.
- **Backend.** The asset's own: Vulkan on Linux and Windows, Metal on macOS. With several Vulkan devices ggml's own
  default holds (the dedicated GPUs, else the first integrated one); a user's `GGML_VK_VISIBLE_DEVICES` is passed on.
- **Identity.** The engine knows its fingerprint without a start: the GGUF row's record (`Qwen/Qwen3-Embedding-0.6B`,
  the GGUF's sha256, `Q8_0`, last-token pooling, normalised, 1,024 dims, 8,192 tokens, no document prefix, the Qwen3
  query template). Its source kind is `LocalEngine` and its source id `llama`.

### The index: tier 1, tier 2 and the embed worker

- **Tier 1 (`hrafn::index::refresh`).** The file list against the store's blobs: rows (chunks, FTS, symbols) are rebuilt
  only for files whose blob changed, all of them after a chunker change, 64 files to a transaction; files gone from the
  list leave the store. Vectors are keyed by content and live in the vector cache, so a branch switch back embeds
  nothing. A path has a vector too (the cache's `path_vec`): after a refresh that changed files, `path_key` is made to
  hold every base path whose content wants vectors and each of its directories (`dir/`), with `path_key(path)`, the key
  of `path_text(path)` (the path, a newline, then its words split on `/ _ - .` and camelCase). `missing(store, cache,
  limit)` gives `(kind, key, text)` of the keys the cache lacks: the chunk keys in chunk order, each file's path key
  after its chunks', then the path keys of files whose chunks have vectors (a move or a copy embeds only these);
  directories' keys only when `DIR_WEIGHT` is above 0 (`missing_with`'s `dirs`, which the eval sets). Tier 2 writes
  them with `cache.put(kind, dims, rows)`. `refresh(store, listed, read, caches)` counts `keys_missing` over the caches
  given, and the hub then reports the store's live key set to each (`hrafn::hold`). A refresh writes
  with a 64 MB page cache and then puts the store's cache size back and lets the pages go: a file's references land
  all over the name index, and at the default 2 MB that index was most of what references cost tier 1 (6.7 s against
  5.4 s on a drgnx checkout, on the desktop).
- **Tier 1's state is the code store's (`hrafn::state`, batch 5).** One writer, `state::apply` (a pass: the file rows,
  chunks, symbols, references, path keys, the meta stamps and `built_from`, whole files per transaction), and the
  watcher's marks (`mark_dirty`, `mark_due`); everything else is a query.
  - **Its reads.** The pass reads files through the caller's `hrafn::ReadFile`, a `Sync` callback that receives saman's
    `&Blocking` token as an argument and never holds it: each batch's files are read in one hop on saman's `FS` class,
    which gives the callback its thread's token. The search's `now` (`hrafn::NowText`, the files as they are now, for
    re-anchoring) has the same shape: the re-anchored files are read in one `FS` hop.
  - **The dirty set** is the `dirty` table (path, cause, time, an edit stamp): a save marks its path at once, a pass
    that writes the path removes its row in its last transaction, and a pass that fails leaves it. A
    batch reads the newest stamp once, at its first mark, and then counts up, so the first open of a large folder does
    the same work for each file.
  - **The pass** is one meta row, `Idle | Due{cause, at} | Building{since, failures} | Failed{failure, retry_at}`. At open a
    `Building` pass (one a kill cut) runs again at once. Each open makes a pass over everything due, because no event
    tells of what changed while the hub was down. The open itself lists nothing.
  - **A failed pass** is tried again 30 s after its first failure and twice as long after each next one in a row, up to 10
    minutes (`state::RETRIES`, a `styri::Backoff`), because an error that passes by itself sends no event. What can repair
    the cause does not wait for that time: a save that the failed listing did not see (its stamp is above the pass's
    ticket) brings the pass forward to the end of the save's quiet period, a change of git, of the rules or of the deny
    list makes a pass due, and `search/index` runs one at once. The one writer counts the failures
    (`snapshot/tier1.rs`, `pass_failed`): `Building` carries the count, and a pass that succeeds or a new `Due` ends it.
    `search/status` has the kind of the failure (`list` or `store`), the count and the seconds until the next try in
    `failed_pass`. An agent can ask for the status, and git's text can name a file outside the checkout or one that the user
    keeps out, so the text of the error goes to the hub's log only, for `failed_pass` and for `coverage_errors`.
  - **The bytes read are the bytes hashed** (F8): a file whose bytes changed between the listing and the read is left as
    it was and stays dirty.
  - **When it runs** is the due query (`state::due`): a git change or an overflow is due once `index.lock` is gone
    (read at need) and the gitdir has been quiet for 2 s; a saved file once it has been quiet for 100 ms
    (`SAVE_DEBOUNCE`; a burst of saves is one pass, of the last text). The project's driver
    (`Project::start_driver`) runs it: an event of the watcher wakes it, or a deadline. Tier 2 takes no events; a pass that
    left keys missing wakes it.
  - **The driver's pace** (`search::project::pace`): git changes that keep coming put its pass off for at most 30 s from the
    first one, and after a listing it waits for as long as that listing took, so listings take at most half of the time. A
    query does not wait for this pace.
- **Fresh (H3, `state::fresh_of`).** The files an edit wrote within `FRESH_WINDOW` (15 minutes; `file.edit_at`: an
  edit's pass, or a worktree's re-checked saves) whose keys a cache lacks, a query per cache, so one fingerprint filled
  leaves the others' fresh; the cause decides, never a count (a first build or a branch switch is the backlog's).
  `search/query` embeds their missing keys (`hrafn::missing_of`, nothing of the rest) before the vector list, within
  `search.fresh-ms` (150 ms by default, from Task 33's 22–58 ms a key), with a chain of its own past the battery rule.
  The step is bounded in keys (`FRESH_QUERY_KEYS`, 32) and is a task of the project, one at a time for a cache: the
  question waits for it within the limit and starts none while one runs. A request in flight at the limit is not
  dropped (a dropped request was never kept, so each question sent the same texts again, and a worktree that differs
  from the base in many files kept the engine busy): it ends and its vectors are kept, so the next question finds them.
  The lag line adds `pending: N chunks newer than the vectors` (and `Answer::lag_line` says `vectors: pending: N chunks in M
  files`, with exact, keyword and symbol results named as current). Tier 2
  embeds them before the backlog (`SourceChain::fill_fresh`), on battery and while typing; only the backlog waits, and
  nothing clears them but their vectors.
- **A key's failures (`key_state`, F6).** A batch a source fails is cut in halves until the one text it breaks on is
  found (`SourceChain::embed_split`): the rest is filled by the same source, which stays up, and the key is recorded for
  the cache's fingerprint (`state::skip_key`). A skipped key is not missing (`window_of`, the lag's counts and fresh
  pass over it): a text over the model's tokens (`engine::TOO_LONG`) never comes back for that fingerprint, one the
  source broke on comes back after 1 h, doubled after each next failure up to 24 h (`state::revive_keys`, when nothing
  else is missing). Both halves of a cut failing before the source answered anything is the source's failure: it is
  marked down, as before. A text is recorded as the model's fault only after the source answers a short fixed text
  (`control`) and the text, sent alone once more, fails again; at most one control text for a batch. A source that does
  not answer it records nothing. A failure that the source knows to be no text's (`sources::Failed`: no connection, 401,
  403, 429) is marked at once, with no cut and no control text. The control text and the text that is sent again are
  requests as any other: each looks at the deny list first (`sources::Sends`). A message with no text gets no vector.
- **Keep-warm (`search.engine.keep-warm`).** `always` (the default) starts no idle timer: the engine is started when the hub
  chooses it (`LocalEngine::warm`, a self-check job) and stays up until the hub stops, holding `vram_need_mib` of its
  context (about 1.9 GB for the 0.6B model at 8,192 tokens). The engine's label (`EnginePool::identity`) names what its
  process does now (`starting`, `kept warm`, `up`, `stopping`, `refused`, `stopped`), read from the engine's state and
  never from the setting;
  `on-demand` ends it after five idle minutes. On battery `always` is the same as `on-demand`, in each mode of
  `search.battery-gpu`: the engine's owner says `Effect::Rest` when a pool is ready on battery or the power goes to
  battery (`LocalEngine::rest`), and `Effect::Warm` when the charger comes. `doctor` prints which.
- **The query's sign bits (`hrafn/src/memo.rs`).** Read whole once per store, in the background when tier 2 first knows
  the project's model (`query::read_signs`), so that the first question by meaning after a start does not read every
  vector; after that a change is followed: a store
  write reads the key index again (keys that went are dropped, keys that came are looked up one probe each), a cache
  commit appends the vectors past the highest `last_used` read (`NEWER_SQL`, by the `last_used` index). A vector the
  cache collected stays until the next whole read; the re-rank finds no row and skips it.
  One watcher instance per project (`hrafn::HostWatch`, feature `host`) feeds it and serves the main checkout and its
  worktrees: the process's one OS watch (`eitri::watch`, the watch standard): on Linux and Android a mask without open
  and modify, on macOS FSEvents. Events are tagged with their tree (`File{tree, rel}`, `Git{tree}`, `Rules{tree}`, `Lock{tree, held}`, `Overflow`; the longest
  registered root wins, a ref change wakes only the trees on that branch or whose HEAD moved); only the main checkout's
  own events mark its dirty set, and a queue overflow is a doubt of every tree. It watches only what can be indexed: one non-recursive
  watch per directory git does not ignore (one `ls-files --others --ignored --directory` at open; `target/` and
  `.claude/worktrees/` get none), a directory created later is checked with `check-ignore` and added with the files
  already in it, and of the gitdir only itself, `info/` and `refs/`, never `objects/`. When the user's inotify budget is spent
  (`ENOSPC`) the watches already added are dropped and the project runs unwatched, never silently: the state is in
  `status.watch` (`{max_user_watches, projects: [{root, watched, error?}]}`), the hub logs it, and `doctor` prints a
  `watch:` line per unwatched project. A project without watches diffs the blobs at query time
  (`fresh::diff`, at most 2,000 differences named).
- **The device (`hrafn_embed::device`).** A cached choice whose key (model, `ENGINE_VERSION`, each adapter's name and
  driver) matches, one with the mark `battery` (measured there) only on battery; otherwise the first adapter of `order`
  (software adapters dropped, discrete and Metal before integrated) that passes its self-check and the CPU path are
  probed on the model's `data/<model>.selfcheck.json`, and the faster wins. A cosine under 0.999 puts a device out; when
  the CPU path misses too, nothing embeds and only keyword and symbol results remain.
- **Pacing (`hrafn_embed::pace`).** A batch's worst submit over 8 ms halves the token budget, under 4 ms doubles it, up to
  `TOKEN_CAP`; it starts at 2,048 and never stays below the chunk that leads the next batch.
- **The embed worker (`drgnx embed-worker`, `muninn/src/search/worker.rs`).** A child process, the only one
  that opens a GPU, started by `WorkerEmbedder` on demand: JSON lines in (`{"id", "kind": "doc"|"query", "texts"}`) and
  out (`{"id", "vectors"}` or `{"id", "error"}`), first `{"ready": {"device", "name", "why"}}`, and `{"fallback": {"from",
  "reason"}}` when a lost GPU sends the batch again on the CPU path. A query that arrives during a request is answered
  before its next batch. On the CPU path each text of a doc request is a batch of its own, so a question waits for one
  text at most; the index pass pays one forward pass per text there (the GPU path batches by the pacer). It runs at
  nice 10, caps its address space at 2 GiB on the CPU path (llvmpipe could not start a
  thread under the cap, so the GPU path runs without it). On the GPU path it reads its peak resident memory (`getrusage`'s `ru_maxrss`, so on macOS too)
  before each batch instead: over 1.5 GiB it answers the request with the reason and `"exit": true` and exits, and the hub
  starts a fresh worker for the next request (no crash is counted, nothing is retried). It also exits after 300 s idle and
  at the end of its stdin. The hub
  starts it with `--device auto` on AC and `--device cpu` on battery; a query uses whatever worker runs. A worker that dies
  inside a request is started again and the request sent again, once.
- **A project (`search/project.rs`).** The store is `<state>/code/<id>.db`, `id` the first 16 hex characters of the
  sha256 of the main checkout's real path, so a linked worktree shares its main checkout's store. A root the deny-list
  refuses is refused before anything is listed; inside an allowed root every file is checked again. Tier 2 is a chain of
  sources per fingerprint (`search/sources.rs`, below): a server whose own address accepts no connection (the default TEI
  at 127.0.0.1:8080 when it is not running) has no fingerprint in that pass, gets no request and does not make tier 2
  `Failed`, so tier 2 ends `Idle` once the others are done, and the server is asked again at the next change. While no source
  answers at all, tier 2 waits for the events that can change that (the engine owner's snapshot, an install's end,
  `set_sources`); only a remote server has a clock, one probe backoff for each failed source (`project/probes.rs`: 30 s,
  doubling to 10 min), because a server that starts sends no event. Between
  requests it waits while typing holds (3 s from the last `note_typing`). Its state (`Stopped`, `Idle`, `Running`,
  `Typing`, `Battery`, `Paused`, `Failed`) and the vectors written are published for `search/status`. Its embedders are
  `DocEmbedder`s (the built-in model's worker and each server that answers), each wrapped in a `DocSource`; the
  sources that state one fingerprint are one chain, filling that fingerprint's cache (`Project::cache(id)`).
- **The source chain (`search/sources.rs`, `chain.rs`).** Per batch of at most the chain's `max_batch` missing keys (8
  for the built-in model and for servers):
  1. The cache is asked first (a vector that arrived since the keys were read: an import, another repo).
  2. Lookup sources (`SourceKind::Lookup`) get the keys, never a text; the vectors they hold go into the cache.
  3. The keys still missing go, as the texts their keys were made of, to the first source that may be sent text and
     answers: an `Embed` source only when it is on this machine (`embed::is_loopback`) or its provider entry says
     `trusted`, the local engine, the built-in model. A source that fails is marked down and
     the **same** batch goes to the next. Each source has its own backoff (`chain::Chain`, shared with the entity
     embedder: 1, 5, 30 minutes, then 6 hours, on the hub's clock); a source whose wait is over is asked again with
     the next batch, and tier 2 wakes when one is due. While every source is down and none is due,
     `SourceChain::step` reads no store rows.
  A `Guarded` wrapper refuses `embed` for a source that may not be sent text, so a lookup-only source never sees one
  whatever the chain does. `Project::set_sources(sources, names_engine)` is tier 2's sources from then on (the
  models' embedders, the engine, the remotes) and whether the `embed` chain names the engine; why the engine is not among
  them is read from the engine owner's snapshots (`Project::set_engine_view`; a task of the project restates on each
  one), never stored. The hub's task `search:engine-follow` gives each open project its sources again when the engine's
  access changes kind, cause or device set (`Access::sig`), with no new open; written together and one
  transition: a change of embedders or of the engine never reopens the project (its sig is its base alone), and tier 2
  with no source waits for one. `Project::add_sources` adds sources in tests.
  **Remote sources (`search/remote.rs`, MP-18).** A `vectors` provider (another machine's `drgnx embed serve`,
  [vector-protocol.md](vector-protocol.md)) is a `RemoteVectors` source: `Lookup` (source 2: keys only) unless its
  entry says `trusted`, then `Embed` (source 3: its `embed` asks `/v1/lookup` for the batch first and sends only the
  misses as texts). Its identity is the first fingerprint of its `/v1/info`; its certificate is pinned on first use.
  A server that repeats the token in its answer has it taken out of the error, the source's reason and the log.
  Entity vectors build no chain (MP-17).
  **The user's state (§11A, `search/manage.rs`).** `Project::pause` writes `index_state = paused` to the store's meta
  and wakes tier 2, which finishes the batch in flight and then holds in its gates (`Waiting(User)`) until `resume`;
  `stop` writes `stopped` and aborts tier 2, and the next refresh that changed files (or `search/index`) resumes it.
  `index now` is the user's too, kept in the same row (`on now`, `paused now`): a restart, a stop or a resume keep it
  until the index is complete. Only a look (`Inner::look`, `search/project/run.rs`) that says `Complete` ends it: there is a
  source, each source answered, each cache opened, tier 1 has no work (`hrafn::state::tier1_waits`: the base is built and no
  file is dirty), and no key of the files or of the history is missing. A source that is down, or in its backoff, is
  `Unknown`, and `index now` stays on. The next look comes from an event (`set_sources`, the engine's snapshot, a file, the
  user), or at the probe deadline of a remote source, which sends no event (`PROBE_BACKOFF`, 30 s and more). A deadline
  that passes in the middle of a round is over at the round's end, so the next round asks that source at once, also when
  the look found its work. Each ask counts
  `Inner::now_asks` up, in memory; the look reads the number before it begins and the end names it, so an ask that is newer
  than the look stays. The two parts have one writer (`Inner::change_user`, `search/project/user.rs`): the
  changes take turns in an ordered owner, and each reads the value, computes the new one from it, writes the store and
  then the memory, so a `stop` that comes while tier 2 ends an `index now` keeps its part, and the store and the memory
  end the same. A closed root's row is written by `manage::set_closed`, in a turn of the project's slot (the hub's
  `search/methods/user.rs`), so no project is open or opens meanwhile: the row has one writer at each time.
  The user's pause is checked before any automatic gate, so the battery's end
  never lifts it. **Tier 2's state is one value** (`Inner::tier2_state`): the user's state first (`Waiting(User)`),
  then no source (`Waiting(NoSource(engine's reason))`), then what the loop's last pass did (`Idle`, `Running`,
  `Waiting(Typing | Battery | Load | DiskFloor | NoSource)`, `Failed{reason: Store | Cache | Down, retry_at}`). The
  loop writes only its pass; each input's writer restates the value under the watch's lock. A failure says when it is
  tried again (a down source's due time, else `tier2::RETRY_BACKOFF`, 30 s and more) and tier 2 tries it then by itself.
  `Project::state()` is `RootState` (`Idle`, `Running`, `Paused(PauseWhy)`, `Stopped`) read from that value, the
  user's reason first; a failure is `Paused(Failed(reason))`.
  `manage::delete_root` removes a closed root's store files and packs and drops its holds in every cache
  (`VectorCache::drop_holder`, which deletes only the keys no other holder holds).
  **Order of work (MP-14).** `missing_first(store, cache, n, order)` takes the chunks of `order`'s paths first (open
  files from `Project::order_hint`, files the history feed names as edited, then the paths of the newest 300 commits,
  at most 500 paths), then the rest in chunk order. **The built-in model's chain** (its own fingerprint, its own
  vectors) steps only in a pass where no main chain filled anything (MP-15). **Battery:** the local sources (built-in,
  local engine) wait unless `index now` or `search.battery-engine` is on (it is by default); remote sources are never held, and
  `Waiting(Battery)` shows only when a local source is all there is. `search/status` has `sources`: per fingerprint the
  chain's entries (`cache`, then each source with `answering`, `down` and why, `held` or `no text`).
- **The query (`hrafn::query`).** Lists from the routes, fused by RRF (k = 60): an exact one-identifier query pins its
  definitions first (non-test before test, then by kind); prefix and trigram name matches from the identifier-like
  tokens of a question add a list that is never pinned; a token that names a file adds a path list; `bm25(chunk_fts, 5,
  2, 1)` ranks identifier phrases on `symbols` and words over `doc` and `body` on the FTS index alone
  (`KEYWORD_RANK_SQL`, the best 400), and the view's predicate (`VISIBLE_SQL`) is applied to that ranking in order
  until 100 chunks are seen (the ranking is asked again for four times as many when the view hides most of it: still
  filtered before the limit, but only candidates are probed; joining every match first was 80 of 143 ms at 50,000
  chunks, where a common word matches 40,000); vectors are scanned by Hamming
  distance over the sign bits of the cache's chunk vectors whose keys are the store's own, and the nearest 200 keys
  are re-ranked: each key is every place the view
  sees its text (`KEY_CHUNKS_SQL`: one place per chunk row, at most 8, under its first path: a text in two files of one parse key is one hit, as on the keyword route), and
  each place scores `dot8(q, chunk) + PATH_WEIGHT · dot8(q, its path's vector) + DIR_WEIGHT · the best dot8(q, one of
  its directories' vectors)`, the best 50 kept (`Query::path_weight` and `dir_weight`, `hrafn::query`'s constants
  except in an eval that tunes them: both 0.1, the best mean chunk MRR@10 of the four sets' dev halves with Qwen3; a path or directory without a vector adds nothing; each is read once per query,
  by a primary-key probe of the cache's `chunk_vec` or `path_vec`, `VEC_SQL` and `PATH_VEC_SQL`). A test or generated
  file keeps half
  its score. Hits in files changed since indexing are looked for again by their first line, else their symbol (20 files,
  50 ms). The scope (`code`, which holds tests below it, `tests`, `docs`, `all`) filters by file class. `auto`, the
  agents' `search` with no scope, ranks the lists once and cuts two groups out of them, code (as `code`, byte for
  byte) and docs; `hrafn::query::mix` keeps the first k code hits, then 3 docs, or as many as fill k. A path, glob or
  git scope (`Extra::paths`), and the scopes `tests` and `docs`, go before every limit: `query.rs` finds the chunks
  that they keep first and makes every list of those alone, and at most 2,000 of them (`SMALL`) are compared whole.
  The default scopes cut after the lists; when that leaves nothing though the lists had hits, the question is ranked
  again among the scope's files. The reranker orders the code group only. Every answer has the
  lag line.
  A query reads indexes and small tables, never the `chunk` table (its rows hold their text): the lag's counts run on
  `chunk_embed`, name prefixes on `symbol_name_nc` (`like` ignores case, so the index has the same collation), path
  tokens on `file`, and the vector scan reads the cache's `chunk_vec` alone, looking a key's chunks up only for a
  vector that can enter the best 200. Each is a plan test in `hrafn/tests/query.rs`. The lag's counts and the vectors'
  sign bits are kept between two changes of the store or the cache (`hrafn/src/memo.rs`: the key is the version
  of each file, `urdr::Handle::version`, which the file's one writer raises with each commit; a query takes the versions
  before its read begins, so a kept value is never older than its key), so a query between two index writes reads neither again: at 100,000 chunks they were 38 and
  28 ms of each query. `what_a_query_keeps_ends_at_the_next_write` pins that a write ends them. Store schema 2 adds the two indexes; schema 3 widens `chunk_embed` to `(embed, key, path, blob)` and the path list reads the base's `file` rows by primary key.
- **The methods (`search/methods.rs`).** `Hub` (`Front::search`) opens a project on first use of its root and runs its
  driver (`Project::tick` when the watcher pushes an event, and when the quiet period of a save or git change taken is
  over (`Project::tick_in`); no timer looks, dropped with the project); `search/query` refreshes tier 1 when
  the files changed (the watcher's events, else a blob diff), picks the model (`search::prefer`), embeds the question
  with it and answers; `search/status`, `search/index`, `search/embedders`, `search/model-download` (consent checked
  against the model's size; the projects open again once it lands) and `search/typing` are the others. All are the
  user's: an agent has no search method. A project's rules are `.drgnx/search.toml` (read at every listing; a file that does
  not read is an error the listing reports) and the editor's per-project `drgnx-search-{rules,off}`
  (`overrides::PER_PROJECT`); `search/why` says which layer decided a file.
- **The embed role and its sources.** The shipped `embed` role is `(llama)`: the `llama` preset, of kind `llama`, is the
  local engine (§"The local engine"), which has no URL and which the gateway never forwards to. It takes part only once
  its download was consented and is in place; until then it is not in the chain and the chain goes on (the built-in
  model, as `drgnx-search-builtin` says). TEI and Ollama stay providers the user runs and names in the role (their
  fingerprints from `/info` and `/api/show`); the hub starts neither. The work graph's entity vectors (MP-17) take the
  engine, the built-in model and servers on this machine only: a provider elsewhere never gets work-graph text.
- **The usage golden (`hrafn::eval::usages`, `eval/drgnx/usages.jsonl`).** About forty names of drgnx's own tree at a
  pinned commit (`USAGES_PIN`), each with its definitions and the files that use it, read from the code: types,
  constants, statics, fields, `Self::` and path calls, trait methods, generics, `impl` heads, macros, `Type::name`
  and exact texts. The row `usage_golden::every_listed_usage_is_found_at_the_pin` reads the files at the pin from the
  checkout's git, indexes them and asks `code op=usages` (a text: the search); every listed definition and site must be
  found, and a miss prints per kind with every answer. A pattern the reference queries miss fails this row rather than
  an agent's search; a new pattern gets a case here. Move the pin only by rewriting the cases' lines and sites at it.
- **The hand-written set (`hrafn::eval::hand`, `eval/drgnx/hand.jsonl`).** Fifty questions about drgnx's own code, written
  by hand (none names its file or a path), one stratum `hand`, the history sets' row format: `eval run --set hand` runs
  it with the same runner, and `eval compare` gates a change on it beside the history questions (it keeps a change from
  being tuned to how commits are worded). Its rows are frozen: a question whose file moved is replaced by a new id.
  The test `hand_set` holds the shape (50 rows, every answer a file of the tree, no question names its answer) and
  scores it on fixture answers; the run that uses the model and the GPU is the user's to start.
- **The reranker (`hrafn::rerank`, `muninn::search::rerank`).** A cross-encoder over the first 30 hits of the fused
  list (`rerank::apply` puts them in its order, marks them with the route `rerank`, and leaves the answer alone when it
  fails). The engine is the embedder's own process kind: `LlamaRerank` posts `llama-server --reranking --pooling rank`'s
  `/v1/rerank` and reads each document's `relevance_score` by `index`. The install's proof (`rerank::check_installable`)
  asks a known set of three documents and refuses a model whose scores are all alike (a GGUF without its
  `tokenizer.chat_template.rerank` scores every pair near zero) or whose first-ranked is not the answering one.
  - **The model** is `hrafn_embed::RERANK_MODEL` (Qwen3-Reranker-0.6B Q8_0 from `ggml-org`, pinned by commit, sha256
    and size; Apache-2.0). `search/model-download` takes the list `hrafn_embed::engine_pins()` (the embedder's GGUF,
    then the reranker's), so the consent names both and its total is their sum with the engine asset; both land in the
    model store as `<models>/<id>/<file>`. The embedder's install row alone says the engine is installed: the reranker
    is used when its file is there at its size.
  - **The lane** (`muninn::search::engine::RerankEngine`) is `llama-server --reranking --pooling rank -c 8192 -np 1` on
    the first member's engine build and GPU (`--device D --split-mode none -ngl 999`), under the hub's limits. A lane
    with no GPU device is refused with the reason: there is no CPU fallback. It starts at the first request, is proved
    by `check_installable` at each start (a file that fails is refused until the hub restarts), and its process group is
    killed when it is dropped or dies and starts again. The pool hands it out (`EnginePool::reranker`).
  - **The switch** is `search.rerank` (default off, machine setting). On, `search/query` calls
    `rerank::search_reranked`: the search asks for at least 30 hits, the first 30 are reordered, the answer is cut to
    `k`, and a failing or absent reranker leaves the fused answer with a notice. Its default is the eval's to set: a
    significant MRR@10 gain for at most 40 ms added.
  - **The eval switches** `eval run … --no-centre` (sign bits around zero: `VectorCache::set_centring(false)`) and
    `--rerank-port N` (a running reranking server, proved first) measure the two policies, so each default is set by a
    number; the run's text names the policy it was taken with.
- **The eval (`hrafn::eval`, `drgnx search eval`).** `eval gen ROOT` makes questions from the project's own history
  (commit subjects without ticket ids, dropping those that name an identifier; the answer is the top-level forms the
  commit changed, found again at HEAD by name) into `crates/hub/hrafn/eval/<project>/{dev,test}.jsonl`, which are
  frozen once written. `eval run ROOT --model ID --device cpu|gpu:ADAPTER` indexes the project into a scratch store,
  embeds it in-process with the model, asks the set and prints MRR@10 and nDCG@10 (chunk level), recall@5/@10 and
  file MRR@10 (file level: the first hit in a target file, whatever its symbol) with bootstrap intervals per stratum,
  and writes the run as JSON. `eval compare [--by chunk|file|floor] A.json B.json` is the gate, as restated on 2026-11-10 (the hrafn-agent-tools
  plan, Task 4) for every language added since: `--by chunk` passes when the paired difference of MRR@10 is at least 0,
  `--by file` when the upper bound of the difference of file MRR@10 (fair to a chunker that gives a language no symbols)
  is at least 0; the strata are printed and never gate. `--by floor` is the non-regression check of a language nothing was
  added to (drgnx's own set): the lower bound of the MRR@10 difference at least -0.01 overall and -0.03 per stratum of 30
  rows or more. Whatever the rule, the index has no coverage error and exact-symbol recall@1 is 1.0. A report from before file MRR was measured is
  refused by `--by file`. `eval run … --map TOKENS` also measures the repo map's yield at that budget, per question:
  def-yield (the share of its target definitions shown) and file-yield (the share of its target files), with
  intervals per stratum, for three contexts of the same token estimate: `map` (the global map, tests and docs
  included), `map-around-search` (the top 5 hits' chunks, then the map focused on their files in what is left; the
  focus files themselves are not in a focused map, so the hits stand for them) and `search` (hits packed in rank order,
  each with its `path:lines` line). It needs no hub. `eval run … --source SRC` takes the vectors from a server instead
  of the built-in model: `builtin` (the default), `tei:http://HOST:PORT`, `ollama:http://HOST:PORT:MODEL` or
  `llama:http://HOST:PORT`, spoken to directly over HTTP (`embed_direct::Direct`: TEI's `/embed`, Ollama's `/api/embed`
  with `truncate: false` and `num_ctx`, llama.cpp's `/v1/embeddings`; no hub, no gateway, no TLS). The vectors are
  stored under the source's own text as their model id, so a server's vectors never mix with the built-in model's.
  Documents go plain and questions carry `Instruct: <task>\nQuery:<q>` as the hub's do. `--query-source SRC` embeds the
  questions with another source (the same model on another machine, for a parity check); with `--state DIR` the chunk
  vectors already in DIR are reused and no document text is sent. The report JSON has `source` and
  `embed_seconds_per_chunk`. The run prints `embedded N chunks, Ns` after every embed batch of 256 keys, so a slow
  embedder (TEI on the CPU) shows life. `eval run ROOT --dump-chunks N --out FILE` only indexes and writes N of the project's chunk
  texts (evenly spread; documents plain, as tier 2 embeds them) to FILE as `{"texts": [...]}`, opening no model: the
  engine's parity check and its self-check reference come from such a dump.
- **The MCP tools (`ratatoskr`'s `search_mcp.rs`).** A session whose `mcp/session` came while `drgnx-agents-mcp` holds `search` gets
  `search.sock` beside `mcp.sock` (recorded in the session's row, so it is bound again at a restart and closed with the
  session): the tools `search` (`query`, `scope`, `k`), `symbols` (`name`, `match`, `kind`, `path`, `scope`, `k`) and
  `outline` (`path`, `docs`), pinned to the session's `cwd`; the paths a tool takes are relative and stay inside it.
  The history tools `commits` and `commit`, and `search` with `scope: history`, are `search/commits` and `search/commit`
  ("The history index").
  **`worktree`:** every question tool (`search`, `symbols`, `outline`, `code op=map`, `code op=usages`, `commits`, `commit`)
  takes an optional
  absolute `worktree`, and its description says "pass your worktree when you work in one". It is accepted only when
  `git worktree list` of the pinned root names it (`mcp::view_root`; a path with `..`, a relative one, another
  repository or a plain folder is refused with `worktree: …` and the rule), so an agent still cannot ask about another
  project. The `code` tool of an outside agent also takes the main checkout or a worktree of a project the hub indexes
  (`search/list`) whose main checkout lies inside the agent's folder (`SearchCtx::home`); nothing outside the folder. The question then goes to the hub with that worktree as its root, and `Project::view_for` answers from its
  overlay ("Worktrees in the hub"); the lag line (or a structural answer's last line) says `worktree: N files differ
  from the base`. Without it the tool answers as before.
  An agent outside drgnx asks the same questions through the `code` tool of the one server `drgnx` (its `op` names the
  tool above: `files`, `symbols`, `outline`, `map`, `usages`, `commits`, `commit`, `index`, `status`, `why`, `at`,
  `bases`, `searches`, `search`); `drgnx search mcp` and `mcp/search-attach` are gone. `drgnx search
  index|query|symbols|outline` are
  terminal clients of the `search/*` methods, and `search list|status|pause|resume|stop|delete` manage every root's
  index (`delete` asks first unless `--yes`). The tools `code op=index` and `code op=status` (no arguments) read every
  root's state and the session folder's; the MCP tools may call only `mcp::MCP_METHODS` (reading, `list`, `status`):
  pausing, resuming, stopping and deleting are the user's, and no tool does them.
- **Servers as embedders (`embed.rs`, `Gate::embedders`).** The providers of kind `tei` and `ollama` with the `embed`
  capability embed through the hub's own gateway listener (`/p/ID/embed`, `/p/ID/api/embed`), so each request is in
  `spend`. An Ollama provider needs the model the `embed` role names for it. **A server's model is its fingerprint**, not
  a label: `DocEmbedder::probe` asks what the server is now and answers an `Identity`. TEI: `GET /info` (`model_id`,
  `model_sha`, `model_dtype`, pooling, `max_input_length`) and one embed of `embed::PROBE_TEXT` for the dims
  (`record_from_tei`). Ollama: `POST /api/show` and the `/api/tags` digest, plus the same probe embed
  (`record_from_ollama`); every Ollama embed sets `truncate: false` and `options.num_ctx` to the record's token limit, so
  a long chunk is an error, never a quietly cut vector. The probes go through the gateway too (`/info`, `/api/show` and
  `/api/tags` are among the paths an editor token reaches), so they are in `spend`; the probe embed is made once per
  answer of `/info` or `/api/show` (an unchanged answer reuses its dims). A server whose answer changes between probes
  (another model under the same URL) is another fingerprint: tier 2 probes before each batch, writes it under the new
  hex, into that fingerprint's cache file, and the old one's file stays (`search_fingerprint::swapped_server_model_is_a_new_fingerprint_and_old_vectors_stay`).
  A server that has not answered a probe has no fingerprint and embeds nothing; the entity chain knows it as
  `unprobed:<provider>`, which no vector is ever stored under. `VectorCache::put(kind, dims, rows)` refuses a
  row whose length is not `dims`, and tier 2 then publishes `Failed{reason: Cache("<label>: N dims, the fingerprint says D"), retry_at}` and
  writes nothing of that batch. The calls that only need the fingerprint (a query, `Hub::project`'s sources, the joined
  fingerprints, so a changed probe is `Project::set_sources`) probe at need, one probe of a server in flight at a time:
  a call that asks while one runs takes its answer, and nothing is kept after it (no time to live). A query to a
  server carries `Instruct: <task>\nQuery:<q>`; documents go plain. `search::prefer(builtin, servers)` works on
  fingerprints and picks the model a query uses: an answering server with at least 95 % of the live chunks covered, else
  the built-in model (unless `drgnx-search-builtin` is nil), else an answering server whatever it covers. The answers
  carry the fingerprint as `model` and the model's name as `label`; clients print the label. `embed::answered_family` is the doctor's probe of which address family answers; `localhost` of a local
  server's URL is used as `127.0.0.1`. The hub never starts a server. The entity embedder (`embed::run`) fills with the
  first embedder in line that answers, a server before the built-in model, and each model keeps its own vector
  (`entity_vec` is keyed `(n, model)`), so a server that comes back finds its vectors still there.
  `ratatoskr-mock embed` is the test stand-in for TEI, Ollama and llama.cpp (`tests/search_prefer.rs`,
  `tests/search_eval_sources.rs`).
- **The embed chain (`embed::Chain`, `embed::Driver`, `embed::Shared`).** The entity embedder's embedders are a chain in
  the user's order (the `embed` role's steps, `embed::ordered`): the chain is never reordered or extended, and the
  built-in model goes last only when no step names it and `drgnx-search-builtin` is on. A batch goes to the first
  embedder that answers; one that fails is passed over for that batch (fall-through), and the rest of the chain
  answers. A failing embedder backs off on the hub's clock (`embed::backoff`, `BACKOFF`): 1 minute after its first
  failure in a row, 5 after the second, 30 after the third, then every 6 hours. When the wait is over it is asked again
  with one text (`Chain::probes_due`), and an answer (`Chain::answered`) resets the backoff, so the preferred embedder
  takes over again. While every embedder is down a round does no record work. The embedder has one owner task
  (`server::embed_step`), and it waits on events: the store that became ready (`WriterHandle::state_watch`), a text
  written by the hub or perhaps by another process (`texts_watch`: it only starts the quiet minute over), and a chain that may be another one or Retry now
  (`Shared::moved`, `retry_now`: the settings, a model's install row, the engine's snapshots). Its one clock is the
  driver's deadline (`Driver::next_in`): the end of the quiet minute of a round that is owed, or a down embedder's wait.
  A round is owed at the start, after a text, when the chain has another model or one answers again, and after a round
  that stopped or reached `ROUND_MAX`; with nothing owed an idle hub runs none. While the user's deny file has a problem,
  bypassed or not, no entity is sent (`Looked::vectors` has no list): the round stays owed, a running one ends before
  its next batch, and the next list wakes the owner (`SharedDeny::changes`). A change of state is one log line, and
  the Notices row `embed-chain` follows the chain (`embed::notice_text`: which embedder is not answering and what takes
  its place, or that search falls back to text). It is cleared when everything answers. `search/embed-retry` (Retry now)
  probes every backing-off embedder at once (`Chain::retry_now`), and `search/embedders` lists the chain
  as `chain` (`ChainEntry`: model, label, `answering` or `backing-off`, when it is asked again, why it failed). The hub
  never starts a provider, in any of this.

Tests read the real models from a read-only volume (`DRGNX_TEST_MODELS`) and **fail** when it's unset; they never skip.
`tests/fixtures/<model>.json` holds what CI can't make: reference vectors for token-id lists of 1, 2, 128, 129, 130, 1,023
and 1,024 tokens (the edges of the 129-token local span and of the 1,024 cap), and for 4 chunks and 2 queries. Those come
from a direct forward pass in Transformers, f32, batch 1, CLS, L2-normalised. `data/<model>.selfcheck.json` is one fixed
text of 167 tokens, longer than the local span so both attention paths run, with its vector.

GPU tests name their adapter in `DRGNX_TEST_ADAPTER` (a substring of its name) and fail when it's unset or matches nothing;
production skips software adapters, a test's named adapter doesn't. `tests/parity_gpu.rs` runs the real shaders on llvmpipe, Mesa's
software Vulkan, so no GPU is needed; `full_references_*` (`#[ignore]`) are for a real GPU, as are the rows of `tests/timing.rs` (a timing file: the real-time lint exempts it),
which print throughput, query time and the stall a second process sees on the same card, and assert nothing. Its `bench_cpu`
row prints the CPU path's figures and needs no GPU. `tests/parity_cpu.rs` holds the CPU path against the references, and
`cpu_and_gpu_agree` in `parity_gpu.rs` holds the two paths against each other. A debug build on macOS ignores
`parity_cpu`'s rows (over a minute unoptimised in the macOS tests job); runtime.yml's `macos-perf` job runs them in
release.

## Building and installing Ratatoskr

Users get the binary from install.sh and `drgnx update`; both call `drgnx runtime` (bin/drgnx, plain bash):

- `drgnx runtime build [--install] [--prefix DIR]`: `cargo build --release --locked -j N --manifest-path
  Cargo.toml -p ratatoskr`, with **no** `test-hooks` feature. The cargo is the one in `<data>/cargo`
  (install.sh records it, with `RUSTUP_HOME`/`CARGO_HOME` lines for a private rustup), else `cargo` on `PATH`; neither:
  exit 1, "no Rust toolchain: run install.sh again". `CARGO_TARGET_DIR` is `<cache>/ratatoskr-target`, `CARGO_HOME`
  `<cache>/cargo` unless the record sets it, the binary's commit and checkout are no longer compiled in: they are
  the stamp that `drgnx version --stamp` writes after the build (the install stage does it), and a binary nobody
  stamped says `unknown` (`hub.md`, "The stamp"). On Linux with a user systemd
  the build runs in `systemd-run --user --scope` with `MemoryMax` min(jobs x 1536 MiB + 1 GiB, available - 1 GiB) and
  `MemorySwapMax=0`; without one, `-j` alone and a note. macOS has no cap. It then builds `drgnx-key` the same way
  (`-p sleipnir --no-default-features --features std-owners --bin drgnx-key`; a failure fails the build), and the relay sidecar and a static
  `drgnx-key` for `<arch>-unknown-linux-musl` into `<cache>/ratatoskr-px-target` (a failure there only warns).
- `drgnx runtime install [--prefix DIR]`: refuses a binary whose `version --json` says `"test_hooks": true` (or says
  nothing), copies it to `<data>/bin/drgnx.new` and renames it to `drgnx` (a running hub sees a new inode at
  its resolved path); with `--prefix` links `DIR/bin/drgnx` and `DIR/bin/rtsk`. Beside it, the same way: `drgnx-key`
  (a keyed command job here runs behind it), `drgnx-px-<arch>-linux-musl` and `drgnx-key-<arch>-linux-musl` (a
  container job's relay sidecar and a keyed one's entrypoint); one not built is named and skipped.
- `drgnx update` runs `runtime build --install` as its third step; a failure rolls the update back
  (`DRGNX_UPDATE_RUNTIME_CMD` replaces the step in tests). The doctor's `ratatoskr` check (group Agents) reads
  `drgnx doctor --json`: no binary, test hooks or a bad socket directory fail; a failed runtime update, a binary or
  hub older than the checkout, or a SQLite in 3.7.0 to 3.51.2 (WAL bug) warn.

Tests set `DRGNX_INSTALL_RUNTIME=none` so install.sh runs no toolchain probe or build; `bin/drgnx test --install` builds
for real.

## Fuzzing

`crates/hub/hrista/` is a cargo-fuzz crate with its own `[workspace]` (the product workspace excludes it). It builds on
nightly only: the pin is `nightly-2026-10-15`, set by the CI job and by local runs, never by a `rust-toolchain.toml`
(a toolchain file would make a plain `cargo` there install a nightly). cargo-fuzz needs a C++ compiler for libFuzzer
(`g++`: CI's `fuzz-build` job runs on the Ubuntu runner, which has it; 60 s a target on a push to `main` or `ci/*`, 10 minutes a target
daily, `fuzz_minutes` on demand: [ci.md](ci.md)). CI builds every target once (`cargo fuzz build`, the build `cargo fuzz
run` makes) and passes each of the four shards its targets' binaries as an artifact (`fuzz-bins-N`, one day); a shard
runs each binary as `cargo fuzz run` does (`-artifact_prefix=crates/hub/hrista/artifacts/<target>/`, the corpus directory,
`ASAN_OPTIONS=detect_odr_violation=0`).

| Target | What it feeds |
|---|---|
| `line_codec` | arbitrary bytes, cut into chunks of a size the input picks, through the client line codec, then `parse_strict` on every line |
| `request_prelude` | a line through `dispatch::prelude` (steps 1 to 5, no handler) for every class and several protocol states |
| `hello` | hello params decoded from arbitrary JSON, then `hello()` against a fixed cap: as given, with the correct proof, on a main and on an agent socket, and a second hello |
| `connect_head` | bytes as a proxy request head: the blank-line search, the exactly-`CONNECT target HTTP/1.x` line, then `parse_target` on the target (gleipnir's `fuzzing` feature exposes the entry point) |
| `absolute_head` | bytes as a web proxy's plain-HTTP head: the blank-line search, the absolute-form line and headers, `parse_target`, then the rewritten head, which must have one blank line (at its end), no bare CR or LF, and end in `Connection: close` |
| `host_target` | text through `parse_target`; a success must `Display` back to a string that parses to the same target |
| `sbpl_quote` | text through `sbpl::quote`; a success must read back through `sbpl::sexp` as one string equal to the input |
| `bwrap_version` | text as `bwrap --version` output through `parse_version` and `version_at_floor` |
| `inner_spec` | bytes decoded as the helper's `InnerSpec` (`deny_unknown_fields`); a success must re-encode and decode to the same value |
| `mcp_message` | bytes as the lines of one MCP connection through `mimir::serve` with the 16 `norn` tools over a schema-6 `work.db` (a file from the oracle's fixture, shared by all inputs), as given and after a legacy `initialize` handshake; every answer line must be JSON |
| `jsonrpc_parse` | a line through `jsonrpc::parse` and mimir's `lenient_id`: an error is `-32700` (only for non-JSON) or `-32600`; a parsed request or result has the id `lenient_id` reads |
| `text_one_line` | text (and a length limit and the `header` flag from the first two bytes) through `text::one_line`, `coord_line` and `cut`: no `CONTROL` character (`one_line`: no newline, tab or CR either), never over the limit |
| `put_parsed` | bytes as `graph/put-parsed` params: the registry's decode, then `parsed::dirs` and `put` on an in-memory schema 7 in a tx that is dropped; nothing may panic |
| `task_write_args` | JSON (`@T` is a seeded task's id) as the arguments of the `work` task ops that write, over a schema-7 store: check, typed decode and run of every op; a refusal is an answer |
| `graph_read_args` | the same for `work` ops `graph_neighbors`, `graph_path`, `graph_history`, `graph_who_touched` |
| `trust_fence` | text, author and project (split at NUL) through `trust::fence`: exactly one opening tag at the start and one closing tag at the end, ASCII case ignored |
| `sqlro_sql` | SQL through `graph/sql`'s runner on a WAL store with a pending WAL: the database file and the WAL stay byte for byte as they were (no write, no checkpoint), and the answer comes within the 50 ms deadline plus 100 ms |
| `sse_usage` | bytes through `bifrost::usage::Scanner`, whole, byte by byte and in pieces of sizes the first two bytes pick: the same `Usage` every way, no panic |
| `provider_merge` | a body and OpenRouter restrictions (flags, `only` and `ignore` lines, then the body) through `rewrite::body`: when the restrictions apply, the answer is a JSON object whose `provider` carries all of them; with nothing to apply the bytes stay |
| `gateway_admit` | a request head (token class, listener, header style from the first byte; target and headers as lines) through `admit::head`: an admission belongs to its listener, takes a path of its class and stays under the body cap; a refusal is a 4xx with a JSON body |
| `bridge_line` | bytes (the first picks a line limit) through the bridge's `read_bounded`; every kept line is within the limit and has no newline; `classify` on each text line and `id_in_prefix` on the line cut at every position: no panic |
| `acp_update` | JSON (an object, or an array of them) as an agent's `session/update`s through the session reducer (`agents::session::fuzz_apply`, feature `fuzzing`): each update counts once in `seq`, no panic |
| `report_submit` | JSON as `report_submit`'s arguments over a schema-7 store (as `task_write_args`) |
| `saga_plan` | text through `saga::plan::parse` and `render`: the output equals the input |
| `saga_deferred` | the same through `saga::deferred` |
| `saga_org` | the same through `saga::org` (`board.org`) |
| `plugin_manifest` | bytes through `brokkr::manifest::parse`: no panic, and a manifest that is taken keeps its limits (at most 16 hosts, `kv_bytes` within 1 MiB, one hook per point, a deadline within the point's budget, an object schema, a qualified ability name that fits) |
| `hook_rules` | JSON through `norn::hooks::parse_rules` (`drgnx-agents-hook-rules`): no panic, and a list that is taken has unique ids of 1 to 32 `[a-z0-9-]` and a reason on every rule |
| `drgnx_context` | JSON as an agent's `_drgnx/context` notification and `_drgnx/before_tool` request through the hub's checks (size, own session, schema with unknown fields refused): no panic, a breakdown that is taken respects its bounds and round-trips, one from another session is never taken |
| `cdp_envelope` | bytes as one browser connection through heimdall: NUL-split under a limit the first byte picks, each message's first byte choosing the agent, the browser or the agent's close; every envelope parses or is refused without a panic, whatever goes to the browser is a command with an id and no NUL, and no refused method from the agent reaches it; the same bytes through the frame decoder whole and in two pieces give the same frames |
| `px_frames` | bytes, cut into chunks of a size the first byte picks, through the relay's frame decoder (`ferja::frame::Decoder`): no panic, never more than one frame's bytes held, and the frames it returns re-encode to exactly the bytes it consumed; seed corpus `crates/hub/hrista/corpus/<target>` (hand-made frames and op sequences: a session, the control frames, a key stream, unknown kinds, partial frames) ([drgnx-px.md](drgnx-px.md)) |
| `px_owner` | bytes as the relay sidecar's output into the owner's end (`ferja::owner::run`), its input a sink: no panic, and it ends at the output's end (a partial frame included), by a violation or with the ids used up, never a stall; seed corpus `crates/hub/hrista/corpus/<target>` (hand-made frames and op sequences: a session, the control frames, a key stream, unknown kinds, partial frames) ([drgnx-px.md](drgnx-px.md)) |
| `px_mux` | bytes as a sequence of both ends' inputs into the relay's `Mux` and `Pending` (opens, bytes within the credit, ends, resets, drains, each writer taking a frame, each reader stepping one, frames injected as the peer's): no panic, every `Deliver` within what the end credited and never more than the window queued, and no `FIN` before its stream's last `DATA` or `OPEN` out of id order; seed corpus `crates/hub/hrista/corpus/<target>` (hand-made frames and op sequences: a session, the control frames, a key stream, unknown kinds, partial frames) ([drgnx-px.md](drgnx-px.md)) |

The seed corpus in `fuzz/corpus/<target>/` is the request lines of the conformance rows (phase 1; for `mcp_message` and
`jsonrpc_parse` the JSON-RPC lines the `mcp/*` and `bridge/*` rows send), the unit tables (gleipnir's targets) and, for
the gateway's targets, the SSE fixtures (`test/fixtures/sse`) and a few hand-made heads and bodies; for
`cdp_envelope` it is heimdall's transcripts (`crates/heimdall/tests/data/*.jsonl`, one seed each: `0` agent, `1`
browser, `2` close before each message, NUL after). The
bridge's `classify`, `id_in_prefix` and `read_bounded` are private to `mimir::bridge`; mimir's `fuzzing` feature
exposes them through `bridge::fuzzing` for `bridge_line` (seeds: the `mcp_message` corpus behind a limit byte). A run adds files to the
corpus directory, so run on a scratch copy and keep the repository's seeds as they are.

Local run (keep the toolchain and the crate cache out of `~`: point `RUSTUP_HOME` and `CARGO_HOME` at a scratch
directory):

```
export RUSTUP_HOME=/path/to/scratch/rustup CARGO_HOME=/path/to/scratch/cargo
rustup toolchain install nightly-2026-10-15 --profile minimal
cargo install cargo-fuzz --locked
cp -r crates/hub/hrista/corpus /path/to/scratch/corpus
cargo +nightly-2026-10-15 fuzz run line_codec --fuzz-dir crates/hub/hrista /path/to/scratch/corpus/line_codec \
  -- -max_total_time=60 -rss_limit_mb=2048
```

A crash is written to `crates/hub/hrista/artifacts/<target>/` (ignored by git). Commit the input as a regression test in
`runstav` (or the crate that owns the parser) before fixing it.
