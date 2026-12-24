//! The OS's word that an attempt's folder changed (inotify, Linux): one watch for each live attempt folder, added when
//! the attempt is live and removed when it leaves. The pump reads an attempt's log, result and feeds only when this says
//! its folder changed, or its own state says more is waiting; a pass that nothing asked for would be a timer.
//!
//! Each watch is a subscriber of the process's one OS watch (`eitri::watch`, the watch standard): it tells the loop
//! `Event::Changed` (or `Event::UnitChanged` for a unit's `cgroup.events`) with its attempt, on the owner's thread. It
//! ends when the [`Watch`] drops: dropping removes every watch.

use super::Event;
use super::calls::AttemptKey;
use eitri::watch::{Kinds, Spec, Watch as OsWatch, watch_with};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::mpsc::Sender;

#[cfg(test)]
use std::collections::BTreeSet;
#[cfg(test)]
use std::sync::Mutex;

/// What an attempt's folder says: a file written (modify: one event for each write, none more at its close, so one write
/// is one pass), one moved in (`result.json`, written by rename) or made.
const MASK: Kinds = Kinds::MODIFY.union(Kinds::MOVED_IN).union(Kinds::CREATE);

/// Whether a pump pass takes an attempt: where the OS reports changes, only one whose folder or state changed (DIRTY);
/// where it cannot (no inotify), every one, at the pace the caller keeps.
pub(super) fn takes_pass(watched: bool, dirty: bool) -> bool {
    !watched || dirty
}

/// The file names that the watches of each `Watch` (by its door) have passed on to the loop, and the wake of a test that
/// waits for one: a test cannot otherwise know that the loop was told everything the folder said before.
#[cfg(test)]
static HEARD: Mutex<BTreeMap<std::path::PathBuf, BTreeSet<String>>> = Mutex::new(BTreeMap::new());
#[cfg(test)]
static HEARD_NEW: std::sync::Condvar = std::sync::Condvar::new();

/// The file name of PATH, noted as heard for DOOR.
#[cfg(test)]
fn note_heard(door: &Path, path: &Path) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    saman::lock(&HEARD)
        .entry(door.to_path_buf())
        .or_default()
        .insert(name.to_owned());
    HEARD_NEW.notify_all();
}

/// Only a test looks at what was heard.
#[cfg(not(test))]
fn note_heard(_door: &Path, _path: &Path) {}

/// Waits, at most WITHIN (a bound that fails the test), until the watch of DOOR has told the loop of a file NAME (made or
/// moved in or written): then every event before it has been told too, as the owner tells them in the order they happened.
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
const UNIT_MASK: Kinds = Kinds::MODIFY;

/// What a watch names: an attempt, and whether it is the attempt's unit (`cgroup.events`) or its folder.
type Named = (AttemptKey, bool);

/// The word a watch tells for the attempts it names: one of the loop's `Event`s, given by who makes the watch.
pub(super) type Tell = fn(Vec<AttemptKey>) -> Event;

/// The watches of the live attempts' folders and units.
pub(super) struct Watch {
    events: Sender<Event>,
    /// What a change in an attempt's folder says, and what one in its unit's says.
    folder: Tell,
    unit: Tell,
    /// Each watched attempt's watch, folder (false) and unit (true).
    ids: BTreeMap<Named, OsWatch>,
    /// A watch on a folder that stays (the runner's root): it makes the OS's watch at the start, so a refusal is known
    /// before an attempt is added.
    _door: OsWatch,
    /// Where the test's [`heard`] looks for the names told.
    door_path: std::path::PathBuf,
}

impl Watch {
    /// The watches on the process's one inotify instance; DOOR is a folder that stays (the runner's root); EVENTS is
    /// where FOLDER's words (`Event::Changed`) and UNIT's (`Event::UnitChanged`) go.
    pub(super) fn new(
        door: &Path,
        events: Sender<Event>,
        folder: Tell,
        unit: Tell,
    ) -> io::Result<Watch> {
        let spec = Spec {
            path: door.to_path_buf(),
            kinds: Kinds::REMOVE_SELF,
            recursive: false,
        };
        let door_watch = watch_with(spec, |_| {}).map_err(io::Error::other)?;
        Ok(Watch {
            events,
            folder,
            unit,
            ids: BTreeMap::new(),
            _door: door_watch,
            door_path: door.to_path_buf(),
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
        let spec = Spec {
            path: path.to_path_buf(),
            kinds: if unit { UNIT_MASK } else { MASK },
            recursive: false,
        };
        let (tx, named) = (self.events.clone(), key.clone());
        let door = self.door_path.clone();
        let tell = if unit { self.unit } else { self.folder };
        let watch = watch_with(spec, move |ev| {
            // an overflow (events were lost) comes to each watch: each names its own attempt, so every attempt is named
            let told = tell(vec![named.clone()]);
            // the loop ended: nobody reads the word
            if tx.send(told).is_ok() {
                // told to the loop: a test that waits for a name may go on
                note_heard(&door, &ev.path);
            }
        })
        .map_err(io::Error::other)?;
        self.ids.insert((key, unit), watch);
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
            // the watch ends as it drops
            self.ids.remove(&(key.clone(), unit));
        }
    }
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
            let mut w = Watch::new(&door, tx, Event::Changed, Event::UnitChanged).unwrap();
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
            let mut w = Watch::new(&door, tx, Event::Changed, Event::UnitChanged).unwrap();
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
            let mut w = Watch::new(&door, tx, Event::Changed, Event::UnitChanged).unwrap();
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
