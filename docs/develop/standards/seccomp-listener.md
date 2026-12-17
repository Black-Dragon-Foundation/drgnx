# The seccomp listener

**The rule.** One crate, `njosn`, makes, serves and answers a seccomp user-notification listener. No other crate names
what makes one: `SECCOMP_FILTER_FLAG_NEW_LISTENER`, `SECCOMP_RET_USER_NOTIF` (also as the number `0x7fc00000`), the
`SECCOMP_IOCTL_NOTIF_*` ioctls, `SECCOMP_USER_NOTIF_FLAG_CONTINUE`, `SECCOMP_ADDFD_FLAG_SEND`, `SECCOMP_ADDFD_FLAG_SETFD`
and `rustix::process::pidfd_getfd`.

**Why.** A task can have only one listener above it, and a listener reads another process's memory. Two readers in two
crates would fight for that one place, and each would need its own fixes. The earlier reader in `gleipnir::trace` had
three faults that came from this: a cached `/proc/<pid>/mem` that read the wrong memory after `exec`, a tid-to-tgid cache
that went stale when a tid came back, and an i386 or x32 call that went by unseen. Now there is one reader to fix.

**Doing it right.**

```rust
let fd = njosn::install(&njosn::InstallOptions { calls: njosn::CallSet::Reads, wait_killable: true, restart_before_recv: false })?;
let listener = njosn::Listener::start(fd, njosn::Options::default(), sink)?;
```

- A filter with no listener (`SECCOMP_SET_MODE_FILTER` with an `ERRNO` answer, as gleipnir's deny-list) uses none of
  these names and stays allowed.
- A program that must nest under an outer njosn listener installs through `njosn::install` too: the outer listener
  answers that call with a stream (docs/develop/njosn.md, "Nesting").

**Enforced by:** the scanner rule `no-listener-outside-owner` (`xtask/src/standards/scan.rs`). Owner: `njosn`.
Conformance: `crates/hub/njosn/tests/conformance.rs`; the scanner's own test is in `xtask/tests/standards.rs`.
