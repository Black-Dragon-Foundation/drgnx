# Watch

**The rule.** A watch on a file or a folder goes through `eitri::watch`, never through `notify::recommended_watcher`,
`notify::RecommendedWatcher`, `inotify::Inotify::init` or `libc::inotify_init1`. A process holds one OS watch
instance (on Linux one inotify instance, on macOS one FSEvents stream); each watcher is a subscriber of it.

**Doing it right.**

```rust
use eitri::watch::{Kinds, Spec, watch};

let (w, events) = watch(Spec {
    path: dir.to_path_buf(),
    kinds: Kinds::CREATE | Kinds::MOVED_IN,
    recursive: false,
})?;
let ev = saman::recv_timeout(b, &events, within)?;   // the bound is the command's own; no tick
drop(w);                                             // the watch ends; no event comes after the drop returns
```

- `watch_into(spec, tx, map)` sends each event, through `map`, onto a channel of the caller's own type. Several watches
  may share one `tx`. `map` runs on the owner's thread: it must not block.
- A watcher hears only the [`Kinds`] it asked for. Two watchers of one path both hear each event. An
  `OVERFLOW` event (the OS lost events) goes to every watcher: it looks again.
- On Linux a watcher hears a change under the path that it gave, also when another one named the same folder through a
  link.
- Putting a watch looks its path up, so a network folder that does not answer holds that call. A watch of one path
  on Linux makes the call with no lock held: the other watches, a `sync` and a drop go on. A drop looks no path up.
- `recursive` watches the tree, folders made later included: the owner watches each new folder and sends a `CREATE`
  for the entries it finds in it, so a file made in the gap is not lost.
- Make the watch before the first look, so no change in between is lost; the reader looks again on any event.
- `CLOSE_WRITE` is Linux only; on macOS a write is `MODIFY`. A reader that looks again on every event is the same on both.
- The limit is a typed error: `villa::Kind::Unavailable` with `eitri::watch::limit(&err)` returning
  `Some(Limit::Instances)` (`fs.inotify.max_user_instances`) or `Some(Limit::Watches)`
  (`fs.inotify.max_user_watches`). The message says what to raise. Show it or log it; never drop it.

**Enforced by:** clippy's `disallowed-methods` and `disallowed-types` on the paths in `standards.toml` (the scanner
reads the same list). Owner: `eitri`, which sits under every crate that watches (`kvedja`, which holds the command
line's folder wait, is above `hlaup`, `kanna` and `sleipnir`, so it cannot own it). Conformance:
`crates/hub/eitri/tests/watch.rs` (one process, N watchers, one inotify descriptor).

**Why.** Linux allows 128 inotify instances per user. A watcher that opens its own instance took 7 per hub, and
conformance with several hubs ended with "Too many open files". The one owner thread blocks on its descriptor and wakes
on an event only, so an idle process does nothing here.
