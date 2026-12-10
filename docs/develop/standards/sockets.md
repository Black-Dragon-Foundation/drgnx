# Sockets

**The rule.** A bind or a connect that blocks its thread goes through `stofn::socket`, never through
`std::os::unix::net::UnixListener::bind`, `UnixStream::connect`, `std::net::TcpStream::connect` or `connect_timeout`.
Each call takes saman's `&Blocking` token ([concurrency](concurrency.md)); an async caller awaits its `_async` form,
which runs the call on the `FS` class, or uses tokio's own socket types, which never block.

**Doing it right.**

```rust
let listener = stofn::socket::listen_unix(b, &path)?;
let stream = stofn::socket::connect_unix(b, &path)?;
let tcp = stofn::socket::connect_tcp_timeout(b, &addr, within)?;
```

- `bind_socket(b, path)` is the session socket: a stale socket is removed, the new one gets mode 0600, and the listener is
  non-blocking, so a runtime takes it (`tokio::net::UnixListener::from_std`). `bind_socket_async` does that last step.
- `listen_unix`, `connect_unix`, `connect_tcp` and `connect_tcp_timeout` are the plain std calls with the token. Their
  streams and listeners are std types: the reads, writes and accepts on them are the caller's, on a thread that may wait.

**Enforced by:** clippy's `disallowed-methods` on the four `std` paths. Owner: `stofn`, with `eitri` and `draugr` as
co-owners (`co_owners` in `standards.toml`): both sit under `stofn`, so they cannot call it (the tests of eitri's socket
rename, draugr's own sockets). Conformance: `crates/hub/stofn/tests/conformance.rs`; the test that every crate bans each
path is `crates/hub/eitri/tests/blocking_ban.rs`.

**Why.** A connect waits for the peer's queue and a bind waits for the disk. On a runtime worker either stalls every task
on that thread; the token names the thread that may wait.
