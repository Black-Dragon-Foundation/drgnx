//! The OS's word that an attempt's folder changed (inotify, Linux): one watch for each live attempt folder, added when
//! the attempt is live and removed when it leaves. The pump reads an attempt's log, result and feeds only when this says
//! its folder changed, or its own state says more is waiting; a pass that nothing asked for would be a timer.
//!
//! One reader thread (`serve-watch`) blocks in `read` on the inotify descriptor and tells the loop `Event::Changed`
//! with the attempts a batch of events names, each once. It ends when the [`Watch`] drops: dropping removes every
//! watch, and the kernel's `IN_IGNORED` for each wakes the thread, which then sees its stop flag.

use super::Event;
use super::calls::AttemptKey;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// What an attempt's folder says: a file written (`IN_MODIFY`: one event for each write, none more at its close, so one
/// write is one pass), one moved in (`result.json`, written by rename) or made.
const MASK: u32 = libc::IN_MODIFY | libc::IN_MOVED_TO | libc::IN_CREATE;

/// The size of an `inotify_event`'s fixed part: `wd`, `mask`, `cookie`, `len`.
const HEADER: usize = 16;

/// Whether a pump pass takes an attempt: where the OS reports changes, only one whose folder or state changed (DIRTY);
/// where it cannot (no inotify), every one, at the pace the caller keeps.
pub(super) fn takes_pass(watched: bool, dirty: bool) -> bool {
    !watched || dirty
}

/// The file names the reader thread of each `Watch` (by its door) has passed on to the loop, and the wake of a test that
/// waits for one: a test cannot otherwise know that the thread has told the loop everything the folder said before.
#[cfg(test)]
static HEARD: Mutex<BTreeMap<std::path::PathBuf, BTreeSet<String>>> = Mutex::new(BTreeMap::new());
#[cfg(test)]
static HEARD_NEW: std::sync::Condvar = std::sync::Condvar::new();

/// The names BUF's events (a batch of `inotify_event`s) carry, noted as heard for DOOR.
#[cfg(test)]
fn note_heard(door: &Path, buf: &[u8]) {
    let mut at = 0;
    let mut names = BTreeSet::new();
    while at + HEADER <= buf.len() {
        let len =
            u32::from_ne_bytes([buf[at + 12], buf[at + 13], buf[at + 14], buf[at + 15]]) as usize;
        let name = &buf[(at + HEADER).min(buf.len())..(at + HEADER + len).min(buf.len())];
        let name = name.split(|c| *c == 0).next().unwrap_or_default();
        if !name.is_empty() {
            names.insert(String::from_utf8_lossy(name).into_owned());
        }
        at += HEADER + len;
    }
    saman::lock(&HEARD)
        .entry(door.to_path_buf())
        .or_default()
        .extend(names);
    HEARD_NEW.notify_all();
}

/// Waits, at most WITHIN (a bound that fails the test), until the watch of DOOR has told the loop of a file NAME (made or
/// moved in or written): then every event before it has been told too, as the kernel gives them in the order they happened.
#[cfg(test)]
pub(super) fn heard(door: &Path, name: &str, within: std::time::Duration) -> bool {
    let guard = saman::lock(&HEARD);
    let (guard, _) = HEARD_NEW
        .wait_timeout_while(guard, within, |m| {
            !m.get(door).is_some_and(|names| names.contains(name))
        })
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get(door).is_some_and(|names| names.contains(name))
}

/// What a unit's `cgroup.events` says: the file is written when `populated` changes (the job's last process left, or
/// the first came).
const UNIT_MASK: u32 = libc::IN_MODIFY;

/// What a watch names: an attempt, and whether it is the attempt's unit (`cgroup.events`) or its folder.
type Named = (AttemptKey, bool);

/// The watches of the live attempts' folders and units.
pub(super) struct Watch {
    fd: Arc<OwnedFd>,
    /// Each watched attempt's descriptors, folder (false) and unit (true).
    ids: BTreeMap<Named, i32>,
    /// The reader thread's map from a descriptor to what it names.
    keys: Arc<Mutex<BTreeMap<i32, Named>>>,
    stop: Arc<AtomicBool>,
    /// A watch on a folder that is never deleted while we run: removing it at the end wakes the reader.
    door: i32,
}

/// `inotify_add_watch` of PATH under MASK_BITS: the descriptor.
fn add_raw(fd: &OwnedFd, path: &Path, mask_bits: u32) -> io::Result<i32> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path with a NUL"))?;
    // SAFETY: FD is a live inotify descriptor and C a NUL-ended path that outlives the call.
    let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), c.as_ptr(), mask_bits) };
    if wd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(wd)
}

/// `inotify_rm_watch` of WD; a descriptor that is gone already (its folder was removed) is no fault.
fn remove_raw(fd: &OwnedFd, wd: i32) {
    // SAFETY: FD is a live inotify descriptor; a stale WD is an `EINVAL` the kernel answers.
    let rc = unsafe { libc::inotify_rm_watch(fd.as_raw_fd(), wd) };
    if rc < 0 {
        tracing::debug!(error = %io::Error::last_os_error(), "a watch was gone already");
    }
}

impl Watch {
    /// The reader thread over a new inotify descriptor; DOOR is a folder that stays (the runner's root); EVENTS is
    /// where `Event::Changed` goes.
    pub(super) fn new(door: &Path, events: Sender<Event>) -> io::Result<Watch> {
        // SAFETY: a plain syscall with a constant flag.
        let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh descriptor from `inotify_init1`, owned by nothing else.
        let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(raw) });
        let door_id = add_raw(&fd, door, libc::IN_DELETE_SELF)?;
        let keys: Arc<Mutex<BTreeMap<i32, Named>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let mut reader = std::fs::File::from(fd.try_clone()?);
        let (seen, halt) = (keys.clone(), stop.clone());
        #[cfg(test)]
        let door_path = door.to_path_buf();
        saman::spawn_thread("serve-watch", move |_b| {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        annall::eline!("sleipnir serve: the folder watch: {e}");
                        break;
                    }
                };
                if halt.load(Ordering::Acquire) {
                    break;
                }
                let (folders, units) = names_in(&buf[..n], &saman::lock(&seen));
                if !folders.is_empty() && events.send(Event::Changed(folders)).is_err() {
                    break;
                }
                if !units.is_empty() && events.send(Event::UnitChanged(units)).is_err() {
                    break;
                }
                // told to the loop: a test that waits for a name may go on
                #[cfg(test)]
                note_heard(&door_path, &buf[..n]);
            }
        })
        .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Watch {
            fd,
            ids: BTreeMap::new(),
            keys,
            stop,
            door: door_id,
        })
    }

    /// Whether the attempt KEY's folder is watched.
    pub(super) fn has(&self, key: &AttemptKey) -> bool {
        self.ids.contains_key(&(key.clone(), false))
    }

    /// Whether the attempt KEY's unit (its `cgroup.events`) is watched.
    pub(super) fn has_unit(&self, key: &AttemptKey) -> bool {
        self.ids.contains_key(&(key.clone(), true))
    }

    /// The attempts whose folder is watched now.
    pub(super) fn watched(&self) -> Vec<AttemptKey> {
        self.ids
            .keys()
            .filter(|(_, unit)| !unit)
            .map(|(k, _)| k.clone())
            .collect()
    }

    fn add_as(&mut self, key: AttemptKey, path: &Path, unit: bool) -> io::Result<()> {
        let wd = add_raw(&self.fd, path, if unit { UNIT_MASK } else { MASK })?;
        saman::lock(&self.keys).insert(wd, (key.clone(), unit));
        self.ids.insert((key, unit), wd);
        Ok(())
    }

    /// Watches DIR for the attempt KEY.
    pub(super) fn add(&mut self, key: AttemptKey, dir: &Path) -> io::Result<()> {
        self.add_as(key, dir, false)
    }

    /// Watches EVENTS (the attempt KEY's slice `cgroup.events`): the kernel writes it when the unit's last process
    /// leaves, which no file of the attempt's folder says when job-exec never wrote its result.
    pub(super) fn add_unit(&mut self, key: AttemptKey, events: &Path) -> io::Result<()> {
        self.add_as(key, events, true)
    }

    /// The attempt KEY left: its watches go, and what its folder or unit says after this is not heard.
    pub(super) fn remove(&mut self, key: &AttemptKey) {
        for unit in [false, true] {
            if let Some(wd) = self.ids.remove(&(key.clone(), unit)) {
                saman::lock(&self.keys).remove(&wd);
                remove_raw(&self.fd, wd);
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for wd in std::mem::take(&mut self.ids).into_values() {
            remove_raw(&self.fd, wd);
        }
        // the last event the reader hears: it sees the stop flag and ends
        remove_raw(&self.fd, self.door);
    }
}

/// The attempts whose folders and whose units BUF's events (a batch of `inotify_event`s) name, each once; a queue
/// overflow names every attempt of both (an event was lost, so anything may have changed).
fn names_in(buf: &[u8], keys: &BTreeMap<i32, Named>) -> (Vec<AttemptKey>, Vec<AttemptKey>) {
    let mut hit: BTreeSet<Named> = BTreeSet::new();
    let mut at = 0;
    while at + HEADER <= buf.len() {
        let word = |o: usize| {
            let mut b = [0u8; 4];
            b.copy_from_slice(&buf[at + o..at + o + 4]);
            b
        };
        let wd = i32::from_ne_bytes(word(0));
        let mask = u32::from_ne_bytes(word(4));
        let len = u32::from_ne_bytes(word(12)) as usize;
        at += HEADER + len;
        if mask & libc::IN_Q_OVERFLOW != 0 {
            hit.extend(keys.values().cloned());
        } else if let Some(k) = keys.get(&wd) {
            hit.insert(k.clone());
        }
    }
    let of = |unit: bool| {
        hit.iter()
            .filter(|(_, u)| *u == unit)
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>()
    };
    (of(false), of(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{TryRecvError, channel};
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(20);

    fn key(job: &str) -> AttemptKey {
        (job.to_string(), 1)
    }

    fn named(b: &saman::Blocking, rx: &std::sync::mpsc::Receiver<Event>) -> Vec<AttemptKey> {
        match saman::recv_timeout(b, rx, WAIT) {
            Ok(Event::Changed(k)) => k,
            _ => panic!("no change came within the bound"),
        }
    }

    /// [D] (proof run 10i: a pump pass started by the end of the last pass, 40k wakes a second) A folder that does not
    /// change is no event; a write in it is an event that names its attempt, and only it (the other attempt's folder did
    /// not change).
    #[test]
    fn a_change_in_a_watched_folder_is_one_event_naming_its_attempt() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (door, a, c) = (
                t.path().join("root"),
                t.path().join("a"),
                t.path().join("c"),
            );
            for d in [&door, &a, &c] {
                eitri::fs::create_dir_all(b, d).unwrap();
            }
            let (tx, rx) = channel();
            let mut w = Watch::new(&door, tx).unwrap();
            w.add(key("a"), &a).unwrap();
            w.add(key("c"), &c).unwrap();
            // nothing changed: nothing is told
            assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
            eitri::replace_file(b, &a.join("log"), b"line\n").unwrap();
            assert_eq!(named(b, &rx), vec![key("a")]);
        })
        .unwrap();
    }

    /// [D] The end of an attempt removes its watch: what its folder says after is not heard, and the watch is not
    /// in the set.
    #[test]
    fn a_removed_attempts_folder_is_no_longer_heard() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (door, a, c) = (
                t.path().join("root"),
                t.path().join("a"),
                t.path().join("c"),
            );
            for d in [&door, &a, &c] {
                eitri::fs::create_dir_all(b, d).unwrap();
            }
            let (tx, rx) = channel();
            let mut w = Watch::new(&door, tx).unwrap();
            w.add(key("a"), &a).unwrap();
            w.add(key("c"), &c).unwrap();
            assert!(w.has(&key("a")));
            w.remove(&key("a"));
            assert!(!w.has(&key("a")));
            assert_eq!(w.watched(), vec![key("c")]);
            eitri::replace_file(b, &a.join("log"), b"after the end\n").unwrap();
            eitri::replace_file(b, &c.join("log"), b"still live\n").unwrap();
            // the first event told is the live attempt's: the removed one's write came first and was not heard
            assert_eq!(named(b, &rx), vec![key("c")]);
        })
        .unwrap();
    }

    /// [D] The gate: with the OS's word a pass takes only an attempt that changed; without it (no inotify) it takes all.
    #[test]
    fn a_watched_attempt_takes_a_pass_only_when_it_changed() {
        assert!(!takes_pass(true, false));
        assert!(takes_pass(true, true));
        assert!(takes_pass(false, false));
        assert!(takes_pass(false, true));
    }

    /// [D] An event batch names each attempt once, and a queue overflow names all (an event was lost).
    #[test]
    fn a_batch_names_each_attempt_once_and_an_overflow_names_all() {
        // a's folder (1), c's folder (2), a's unit (3)
        let keys: BTreeMap<i32, Named> = [
            (1, (key("a"), false)),
            (2, (key("c"), false)),
            (3, (key("a"), true)),
        ]
        .into();
        let ev = |wd: i32, mask: u32| {
            let mut v = wd.to_ne_bytes().to_vec();
            v.extend(mask.to_ne_bytes());
            v.extend(0u32.to_ne_bytes());
            v.extend(0u32.to_ne_bytes());
            v
        };
        let mut batch = ev(1, libc::IN_MODIFY);
        batch.extend(ev(1, libc::IN_CLOSE_WRITE));
        batch.extend(ev(7, libc::IN_MODIFY));
        assert_eq!(names_in(&batch, &keys), (vec![key("a")], vec![]));
        // the unit's file is the unit's word, not the folder's
        assert_eq!(
            names_in(&ev(3, libc::IN_MODIFY), &keys),
            (vec![], vec![key("a")])
        );
        assert_eq!(
            names_in(&ev(-1, libc::IN_Q_OVERFLOW), &keys),
            (vec![key("a"), key("c")], vec![key("a")])
        );
    }

    /// [D] (a unit that ends with no `result.json`) A write to a unit's `cgroup.events` is the unit's event, named by
    /// its attempt, and the folder's watch stays quiet; the attempt's end removes both watches.
    #[test]
    fn a_units_cgroup_events_is_its_own_event_and_goes_with_the_attempt() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (door, a, cg) = (
                t.path().join("root"),
                t.path().join("a"),
                t.path().join("cg"),
            );
            for d in [&door, &a, &cg] {
                eitri::fs::create_dir_all(b, d).unwrap();
            }
            let events = cg.join("cgroup.events");
            eitri::replace_file(b, &events, b"populated 1\n").unwrap();
            let (tx, rx) = channel();
            let mut w = Watch::new(&door, tx).unwrap();
            w.add(key("a"), &a).unwrap();
            w.add_unit(key("a"), &events).unwrap();
            assert!(w.has_unit(&key("a")));
            // the kernel rewrites the file in place: one write, no rename
            let mut f = eitri::open_append(b, &events, None).unwrap();
            std::io::Write::write_all(&mut f, b"populated 0\n").unwrap();
            let heard = saman::recv_timeout(b, &rx, WAIT);
            assert!(
                matches!(&heard, Ok(Event::UnitChanged(k)) if *k == vec![key("a")]),
                "the unit's word came as another event"
            );
            w.remove(&key("a"));
            assert!(!w.has(&key("a")) && !w.has_unit(&key("a")));
        })
        .unwrap();
    }
}
