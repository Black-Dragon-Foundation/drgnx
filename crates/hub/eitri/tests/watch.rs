//! The watch standard (docs/develop/standards/watch.md): one process holds one OS watch instance however many
//! watchers it has; a drop ends a watch; two watchers on one path both hear; the limit is a typed error.
//! test-pattern: D (a temp folder; the events are the OS's, each wait has a bound that fails it in seconds).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use eitri::watch::{Event, Kinds, Limit, Spec, Watch, limit, limit_from_errno, reaches, watch};

/// The bound of one wait for an event: a bound that fails the test, never a clock that decides.
const BOUND: Duration = Duration::from_secs(10);

fn spec(path: &Path, kinds: Kinds, recursive: bool) -> Spec {
    Spec {
        path: path.to_path_buf(),
        kinds,
        recursive,
    }
}

/// A plain write (the file is made in place, so the OS says one create, not a rename).
fn put(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
}

/// The next event on RX, or a failed test.
fn next(rx: &Receiver<Event>) -> Event {
    saman::entry(|b| saman::recv_timeout(b, rx, BOUND))
        .unwrap()
        .expect("an event within the bound")
}

/// Events on RX until one is at PATH.
fn until_path(rx: &Receiver<Event>, path: &Path) -> Event {
    loop {
        let e = next(rx);
        if e.path == path {
            return e;
        }
    }
}

/// How many inotify instances this process holds: the links of `/proc/self/fd` that name one.
fn inotify_fds() -> usize {
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|e| fs::read_link(e.unwrap().path()).ok())
        .filter(|l| l == &PathBuf::from("anon_inode:inotify"))
        .count()
}

fn gone(rx: &Receiver<Event>) -> bool {
    matches!(
        rx.try_recv(),
        Err(TryRecvError::Empty | TryRecvError::Disconnected)
    )
}

#[test]
fn one_process_n_watchers_one_inotify_fd() {
    let d = tempfile::tempdir().unwrap();
    let mut held: Vec<(Watch, Receiver<Event>)> = Vec::new();
    for i in 0..8 {
        let dir = d.path().join(format!("w{i}"));
        fs::create_dir(&dir).unwrap();
        held.push(watch(spec(&dir, Kinds::CREATE, false)).unwrap());
    }
    assert_eq!(inotify_fds(), 1, "eight watches share one instance");
    assert_eq!(eitri::watch::instances(), 1);
    // every one of them still hears its own folder
    for (i, (_w, rx)) in held.iter().enumerate() {
        put(&d.path().join(format!("w{i}/f")), b"x");
        assert_eq!(next(rx).path, d.path().join(format!("w{i}/f")));
    }
}

#[test]
fn drop_stops_events() {
    let d = tempfile::tempdir().unwrap();
    let (w1, rx1) = watch(spec(d.path(), Kinds::CREATE, false)).unwrap();
    // a second watch on the same folder: when it has heard, the owner has gone through the event for the first one
    let (_w2, rx2) = watch(spec(d.path(), Kinds::CREATE, false)).unwrap();
    drop(w1);
    put(&d.path().join("a"), b"x");
    assert_eq!(next(&rx2).path, d.path().join("a"));
    assert!(gone(&rx1), "no event after the drop");
}

#[test]
fn two_watchers_one_path_both_get_the_event() {
    let d = tempfile::tempdir().unwrap();
    let (_w1, rx1) = watch(spec(d.path(), Kinds::CREATE, false)).unwrap();
    let (_w2, rx2) = watch(spec(d.path(), Kinds::CREATE, false)).unwrap();
    put(&d.path().join("a"), b"x");
    assert_eq!(next(&rx1).path, d.path().join("a"));
    assert_eq!(next(&rx2).path, d.path().join("a"));
    assert_eq!(inotify_fds(), 1);
}

#[test]
fn each_watcher_hears_only_the_kinds_it_asked_for() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("f");
    let (_made, rx_made) = watch(spec(d.path(), Kinds::CREATE, false)).unwrap();
    let (_wrote, rx_wrote) =
        watch(spec(d.path(), Kinds::MODIFY | Kinds::CLOSE_WRITE, false)).unwrap();
    put(&f, b"one");
    let made = next(&rx_made);
    assert_eq!(
        (made.path.as_path(), made.kinds),
        (f.as_path(), Kinds::CREATE)
    );
    // the write that made the file is a modify too: the second watcher hears it, the first never does
    let wrote = next(&rx_wrote);
    assert_eq!(wrote.path, f);
    assert!(!wrote.kinds.intersects(Kinds::CREATE), "{wrote:?}");
    assert!(
        gone(&rx_made),
        "the first watcher heard a kind it did not ask for"
    );
}

#[test]
fn the_last_drop_removes_the_watch_and_a_new_one_works() {
    let d = tempfile::tempdir().unwrap();
    let (w, _rx) = watch(spec(d.path(), Kinds::CREATE, false)).unwrap();
    drop(w);
    let (_again, rx) = watch(spec(d.path(), Kinds::CREATE, false)).unwrap();
    put(&d.path().join("a"), b"x");
    assert_eq!(next(&rx).path, d.path().join("a"));
    assert_eq!(inotify_fds(), 1, "the instance stays one");
}

#[test]
fn a_recursive_watch_hears_a_file_in_a_folder_made_after_it() {
    let d = tempfile::tempdir().unwrap();
    let (_w, rx) = watch(spec(d.path(), Kinds::CREATE, true)).unwrap();
    let sub = d.path().join("sub");
    fs::create_dir(&sub).unwrap();
    // made at once: the file may come before the owner has a watch on the new folder, and is told all the same
    put(&sub.join("f"), b"x");
    until_path(&rx, &sub);
    until_path(&rx, &sub.join("f"));
}

#[test]
fn the_limit_is_a_typed_error() {
    assert_eq!(limit_from_errno(libc::EMFILE), Some(Limit::Instances));
    assert_eq!(limit_from_errno(libc::ENOSPC), Some(Limit::Watches));
    assert_eq!(limit_from_errno(libc::ENOENT), None);
    let e = Limit::Watches.error();
    assert_eq!(e.kind(), villa::Kind::Unavailable);
    assert_eq!(limit(&e), Some(Limit::Watches));
    assert!(e.message().contains("max_user_watches"), "{e:?}");
    let e = Limit::Instances.error();
    assert_eq!(limit(&e), Some(Limit::Instances));
    assert!(e.message().contains("max_user_instances"), "{e:?}");
    assert_eq!(limit(&villa::Error::io("another")), None);
}

#[test]
fn a_path_reaches_a_watch_by_components() {
    let w = Path::new("/a/b");
    assert!(reaches(w, false, Path::new("/a/b")));
    assert!(reaches(w, false, Path::new("/a/b/c")));
    assert!(!reaches(w, false, Path::new("/a/b/c/d")));
    assert!(reaches(w, true, Path::new("/a/b/c/d")));
    assert!(
        !reaches(w, true, Path::new("/a/bc")),
        "a text prefix is no parent"
    );
    assert!(!reaches(w, true, Path::new("/a")));
}
