# Sockets

**The rule.** A bind or a connect that blocks its thread goes through `eitri::socket`, never through
`std::os::unix::net::UnixListener::bind`, `UnixStream::connect`, `std::net::TcpStream::connect` or `connect_timeout`.
Each call takes saman's `&Blocking` token ([concurrency](concurrency.md)); an async caller awaits its `_async` form,
which runs the call on the `FS` class, or uses tokio's own socket types, which never block.

**Doing it right.**

```rust
let listener = eitri::socket::listen_unix(b, &path)?;
let stream = eitri::socket::connect_unix(b, &path)?;
let tcp = eitri::socket::connect_tcp_timeout(b, &addr, within)?;
```

- `stofn::socket::bind_socket(b, path)` is the session socket: a stale socket is removed, the new one gets mode 0600, and the listener is
  non-blocking, so a runtime takes it (`tokio::net::UnixListener::from_std`). `bind_socket_async` does that last step.
- `listen_unix`, `connect_unix`, `connect_tcp` and `connect_tcp_timeout` are the plain std calls with the token. Their
  streams and listeners are std types: the reads, writes and accepts on them are the caller's, on a thread that may wait.
- `connect_unix_timeout(b, &path, within)` is for a caller with a deadline: a connect to a listener whose accept queue
  is full waits for as long as the listener does not accept, and this one gives up with `TimedOut`. The hub's clients
  (`kvedja::client`) connect with it.

**Enforced by:** clippy's `disallowed-methods` on the four `std` paths. Owner: `eitri`, which sits under every crate
that binds or connects (`norn` and `gleipnir` among them, which may not depend on `stofn`). Conformance:
`crates/hub/eitri/tests/sockets.rs`; the session socket's test is `crates/hub/stofn/tests/conformance.rs`; the test that
every crate bans each path is `crates/hub/eitri/tests/blocking_ban.rs`.

**Why.** A connect waits for the peer's queue and a bind waits for the disk. On a runtime worker either stalls every task
on that thread; the token names the thread that may wait.
