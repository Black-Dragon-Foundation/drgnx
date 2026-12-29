//! The published snapshot (speed design §2.3, §2.5, §2.6): a view's files as a **base** (a `Vec` sorted by path, the
//! blob ids' table to its ordinals, and the visibility flags of each name, all built once) under a small **delta** of
//! the paths written since. The one writer derives the next value from the current one and the batch's changes, in the
//! same job that commits them, and publishes it ([`Published`]): the current value and the one before it are kept, so a
//! reader whose index transaction is of epoch `e` takes the value of epoch `e`, never a newer one (P4). A fold turns the
//! delta into a new base off the store thread, and a command swaps it in; it changes the representation, not the
//! content, so no epoch moves.

use crate::files::name_flags;
use crate::ngram::Candidates;
use crate::tree::View;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// A file's status as its row's write saw it: what the scan compares to know the bytes are the row's blob (git's
/// racy-clean rule, speed design §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
}

impl Stat {
    /// M's identity, size and times.
    pub fn of(m: &eitri::Meta) -> Stat {
        let ns = |v: i128| i64::try_from(v).unwrap_or(i64::MAX);
        Stat {
            dev: m.dev,
            ino: m.ino,
            size: m.size,
            mtime_ns: ns(m.mtime_ns),
            ctime_ns: ns(m.ctime_ns),
        }
    }

    /// Whether M is this status.
    pub fn is(&self, m: &eitri::Meta) -> bool {
        *self == Stat::of(m)
    }
}

/// A status taken at AT (nanoseconds) is racy while a change could still have left it as it was: its newest time is
/// within this window of AT (a file system's time has a tick).
pub const RACY_NS: i64 = 2_000_000_000;

/// STAT when it can vouch for the bytes it was taken with: its newest time (the change time cannot be set, so any later
/// write moves it) is older than the racy window before AT, the time of the write.
pub fn trusted(stat: Stat, at: i64) -> Option<Stat> {
    (stat.mtime_ns.max(stat.ctime_ns).saturating_add(RACY_NS) <= at).then_some(stat)
}

/// One file as a snapshot holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub blob: String,
    pub class: String,
    pub lang: String,
    pub generated: bool,
    /// Whether its content was parsed (symbols, chunks, vectors): false for a visible text file over the parse cap or
    /// one `.gitattributes` marks generated or vendored, which only the exact modes read.
    pub parsed: bool,
    pub size: u64,
    /// The n-gram index holds its blob: a query it narrows may skip the file. An unindexed file is always read.
    pub indexed: bool,
    /// The index's id of its blob (none: not indexed, so a query it narrows may not skip the file).
    pub nid: Option<u32>,
    /// Its parse is owed: the row is a save's and the chunks, symbols and references come with the next pass.
    pub owed: bool,
    /// Its status when the row was written, when that was clean (older than the racy window): the scan trusts the
    /// bytes whose status is this. None: the scan hashes them.
    pub stat: Option<Stat>,
}

const NONE: u32 = u32::MAX;

/// The bytes of the file lists that the snapshots of this process hold (the memory's owner `search snapshots`).
static BYTES: draugr::heap::Tally = draugr::heap::Tally::new();

/// The estimated memory of the file list of every snapshot of this process, one list for all that share it. The saves not
/// folded in yet are not counted: a new project's first files are such saves until the first fold.
#[must_use]
pub fn kept_snapshot_bytes() -> u64 {
    BYTES.bytes()
}

/// The entries of a view at some epoch, sorted by path, with what a scan needs without a walk of all of them.
#[derive(Debug, Default)]
pub(crate) struct Base {
    paths: Vec<String>,
    entries: Vec<Entry>,
    /// Per entry, the bits of [`name_flags`]: computed once, not per query.
    flags: Vec<u8>,
    /// The ordinal of the first entry of each blob id (by id; [`NONE`] where no entry has it).
    by_nid: Vec<u32>,
    /// The other entries of a blob that is at several paths.
    more: HashMap<u32, Vec<u32>>,
    /// The entries whose blob the index does not hold: a scan always reads them.
    unindexed: Vec<u32>,
    /// Counts the list while it lives ([`BYTES`]); none: it is empty.
    _held: Option<draugr::heap::Held>,
}

impl Base {
    /// ROWS (any order) as a base.
    pub(crate) fn build(mut rows: Vec<(String, Entry)>) -> Base {
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let n = rows.len();
        let mut b = Base {
            paths: Vec::with_capacity(n),
            entries: Vec::with_capacity(n),
            flags: Vec::with_capacity(n),
            ..Base::default()
        };
        for (i, (path, entry)) in rows.into_iter().enumerate() {
            let at = u32::try_from(i).unwrap_or(NONE - 1);
            match entry.nid {
                Some(id) => {
                    let slot = id as usize;
                    if b.by_nid.len() <= slot {
                        b.by_nid.resize(slot + 1, NONE);
                    }
                    if b.by_nid[slot] == NONE {
                        b.by_nid[slot] = at;
                    } else {
                        b.more.entry(id).or_default().push(at);
                    }
                }
                None => b.unindexed.push(at),
            }
            b.flags.push(name_flags(&path));
            b.paths.push(path);
            b.entries.push(entry);
        }
        let held = BYTES.hold(b.bytes());
        Base {
            _held: Some(held),
            ..b
        }
    }

    /// What the list holds: its strings, its entries and its tables.
    fn bytes(&self) -> usize {
        let strings: usize = self.paths.iter().map(String::capacity).sum::<usize>()
            + self
                .entries
                .iter()
                .map(|e| e.blob.capacity() + e.class.capacity() + e.lang.capacity())
                .sum::<usize>();
        strings
            + self.paths.capacity() * size_of::<String>()
            + self.entries.capacity() * size_of::<Entry>()
            + self.flags.capacity()
            + (self.by_nid.capacity() + self.unindexed.capacity()) * size_of::<u32>()
            + self
                .more
                .values()
                .map(|at| size_of::<(u32, Vec<u32>)>() + at.capacity() * size_of::<u32>())
                .sum::<usize>()
    }

    pub(crate) fn len(&self) -> usize {
        self.paths.len()
    }

    fn ordinal(&self, path: &str) -> Option<usize> {
        self.paths.binary_search_by(|p| p.as_str().cmp(path)).ok()
    }

    fn get(&self, path: &str) -> Option<&Entry> {
        self.ordinal(path).map(|i| &self.entries[i])
    }

    /// The entries of blob id ID.
    fn ordinals_of(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        let first = self.by_nid.get(id as usize).copied().filter(|o| *o != NONE);
        first
            .into_iter()
            .chain(self.more.get(&id).into_iter().flatten().copied())
    }
}

/// One path of the delta: its entry (none: the path is gone), and the epoch of the commit that wrote it.
#[derive(Clone, Debug)]
pub(crate) struct DeltaRow {
    pub(crate) entry: Option<Arc<Entry>>,
    pub(crate) epoch: u64,
}

pub(crate) type Delta = BTreeMap<Arc<str>, DeltaRow>;

/// A view's files at one epoch: an immutable value (a base and the delta over it).
#[derive(Clone)]
pub struct Snapshot {
    pub epoch: u64,
    pub view: View,
    base: Arc<Base>,
    delta: Arc<Delta>,
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("epoch", &self.epoch)
            .field("view", &self.view)
            .field("base", &self.base.len())
            .field("delta", &self.delta.len())
            .finish()
    }
}

impl PartialEq for Snapshot {
    fn eq(&self, other: &Snapshot) -> bool {
        self.epoch == other.epoch && self.view == other.view && self.files().eq(other.files())
    }
}

impl Eq for Snapshot {}

/// One file of a snapshot as a scan reads it: its path, its entry and the bits of its name.
pub(crate) struct Target<'a> {
    pub(crate) path: &'a str,
    pub(crate) entry: &'a Entry,
    pub(crate) flags: u8,
}

/// The files of a snapshot, in path order: the base's, the delta's in place of those it names.
struct Files<'a> {
    base: &'a Base,
    next: usize,
    delta: std::iter::Peekable<std::collections::btree_map::Iter<'a, Arc<str>, DeltaRow>>,
}

impl<'a> Iterator for Files<'a> {
    type Item = Target<'a>;

    fn next(&mut self) -> Option<Target<'a>> {
        loop {
            let from_base = self.base.paths.get(self.next).map(String::as_str);
            let from_delta = self.delta.peek().map(|(p, _)| &***p);
            let take_delta = match (from_base, from_delta) {
                (None, None) => return None,
                (Some(_), None) => false,
                (None, Some(_)) => true,
                (Some(b), Some(d)) => match b.cmp(d) {
                    std::cmp::Ordering::Less => false,
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Equal => {
                        // the delta's row stands in place of the base's
                        self.next += 1;
                        true
                    }
                },
            };
            if take_delta {
                let (path, row) = self.delta.next()?;
                if let Some(e) = row.entry.as_deref() {
                    return Some(Target {
                        path,
                        entry: e,
                        flags: name_flags(path),
                    });
                }
                continue;
            }
            let (base, i) = (self.base, self.next);
            self.next += 1;
            return Some(Target {
                path: &base.paths[i],
                entry: &base.entries[i],
                flags: base.flags[i],
            });
        }
    }
}

impl Snapshot {
    pub(crate) fn new(epoch: u64, view: View, base: Base) -> Snapshot {
        Snapshot {
            epoch,
            view,
            base: Arc::new(base),
            delta: Arc::new(Delta::new()),
        }
    }

    /// PATH's entry.
    pub fn get(&self, path: &str) -> Option<&Entry> {
        match self.delta.get(path) {
            Some(row) => row.entry.as_deref(),
            None => self.base.get(path),
        }
    }

    /// Every file, by path.
    pub fn files(&self) -> impl Iterator<Item = (&str, &Entry)> {
        self.targets_all().map(|t| (t.path, t.entry))
    }

    pub(crate) fn targets_all(&self) -> impl Iterator<Item = Target<'_>> {
        Files {
            base: &self.base,
            next: 0,
            delta: self.delta.iter().peekable(),
        }
    }

    pub fn len(&self) -> usize {
        let mut n = self.base.len();
        for (p, row) in self.delta.iter() {
            match (row.entry.is_some(), self.base.ordinal(p).is_some()) {
                (true, false) => n += 1,
                (false, true) => n -= 1,
                _ => {}
            }
        }
        n
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many paths the delta holds over the base (saves not yet folded in).
    pub fn delta_len(&self) -> usize {
        self.delta.len()
    }

    /// The files a scan may have to read, in path order: those NARROW admits (none: all of them). The base's come from
    /// the candidates' ids by its table, so a query touches the candidates and the unindexed files, never every entry.
    pub(crate) fn targets(&self, narrow: Option<&Candidates>) -> Vec<Target<'_>> {
        let Some(narrow) = narrow else {
            return self.targets_all().collect();
        };
        let mut ords: Vec<u32> = Vec::new();
        for id in narrow.ids() {
            ords.extend(self.base.ordinals_of(*id));
        }
        ords.extend_from_slice(&self.base.unindexed);
        ords.sort_unstable();
        ords.dedup();
        let mut out: Vec<Target<'_>> = Vec::with_capacity(ords.len());
        let mut later = self
            .delta
            .iter()
            .filter_map(|(p, row)| {
                row.entry
                    .as_deref()
                    .filter(|e| narrow.admits(e))
                    .map(|e| (p, e))
            })
            .peekable();
        for o in ords {
            let i = o as usize;
            let path = self.base.paths[i].as_str();
            while let Some((dp, e)) = later.next_if(|(dp, _)| &***dp < path) {
                out.push(Target {
                    path: dp,
                    entry: e,
                    flags: name_flags(dp),
                });
            }
            if self.delta.contains_key(path) {
                continue;
            }
            out.push(Target {
                path,
                entry: &self.base.entries[i],
                flags: self.base.flags[i],
            });
        }
        for (dp, e) in later {
            out.push(Target {
                path: dp,
                entry: e,
                flags: name_flags(dp),
            });
        }
        out
    }

    /// This snapshot's files folded into one base (a value computed off the store thread).
    pub(crate) fn fold(&self) -> Fold {
        let rows: Vec<(String, Entry)> = self
            .files()
            .map(|(p, e)| (p.to_string(), e.clone()))
            .collect();
        Fold {
            epoch: self.epoch,
            view: self.view,
            from: Arc::clone(&self.base),
            base: Arc::new(Base::build(rows)),
        }
    }
}

/// A fold of a view's delta into its base, computed at EPOCH and not yet swapped in.
pub struct Fold {
    epoch: u64,
    view: View,
    from: Arc<Base>,
    base: Arc<Base>,
}

impl Fold {
    /// The epoch the fold was computed at.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The view it folds.
    pub fn view(&self) -> View {
        self.view
    }
}

/// What a batch did to the base view's files, which the one writer carries from its transaction to the publish.
#[derive(Debug, Default)]
pub(crate) struct Effects {
    /// Paths written (an entry) or removed (none), the last write of each path standing.
    pub(crate) puts: BTreeMap<String, Option<Entry>>,
    /// A status written to the row of a path at a blob: its entry gets it when it still has that blob.
    pub(crate) stamps: Vec<(String, String, Option<Stat>)>,
    /// Every file went (a reset): the next base is empty.
    pub(crate) reset: bool,
    /// The batch moved what some view holds: its epoch is one more.
    pub(crate) moved: bool,
}

impl Effects {
    pub(crate) fn put(&mut self, path: String, entry: Option<Entry>) {
        self.puts.insert(path, entry);
    }

    pub(crate) fn reset(&mut self) {
        *self = Effects {
            reset: true,
            moved: true,
            ..Effects::default()
        };
    }

    /// A status for PATH's row at BLOB.
    pub(crate) fn stamp(&mut self, path: &str, blob: &str, stat: Option<Stat>) {
        if let Some(Some(e)) = self.puts.get_mut(path)
            && e.blob == blob
        {
            e.stat = stat;
            return;
        }
        self.stamps.push((path.to_string(), blob.to_string(), stat));
    }
}

/// Where a reader of epoch `e` finds its snapshot.
pub(crate) enum At {
    Found(Arc<Snapshot>),
    /// Both kept values are newer: the reader begins again.
    Newer,
    /// The commit of `e` has not been published yet.
    Later,
}

struct Slots {
    current: Arc<Snapshot>,
    previous: Option<Arc<Snapshot>>,
}

/// The base view's published snapshots: the current and the previous one, and the writes in flight.
pub(crate) struct Published {
    slots: Mutex<Slots>,
    cv: Condvar,
    /// Writes sent to the store thread whose publish (or end) is not done yet.
    inflight: AtomicUsize,
}

impl Published {
    pub(crate) fn new(first: Snapshot) -> Published {
        Published {
            slots: Mutex::new(Slots {
                current: Arc::new(first),
                previous: None,
            }),
            cv: Condvar::new(),
            inflight: AtomicUsize::new(0),
        }
    }

    pub(crate) fn current(&self) -> Arc<Snapshot> {
        Arc::clone(&saman::lock(&self.slots).current)
    }

    /// A write is sent: readers who find a commit not published yet wait for it.
    pub(crate) fn begin_write(&self) {
        self.inflight.fetch_add(1, Ordering::SeqCst);
    }

    /// A write ended (published or not): waiters look again.
    pub(crate) fn end_write(&self) {
        let _slots = saman::lock(&self.slots);
        self.inflight.fetch_sub(1, Ordering::SeqCst);
        self.cv.notify_all();
    }

    fn at_in(slots: &Slots, epoch: u64) -> At {
        if slots.current.epoch == epoch {
            At::Found(Arc::clone(&slots.current))
        } else if slots.current.epoch < epoch {
            At::Later
        } else {
            match &slots.previous {
                Some(p) if p.epoch == epoch => At::Found(Arc::clone(p)),
                _ => At::Newer,
            }
        }
    }

    /// The snapshot of EPOCH once its commit is published: this waits (for the publish, an event) while a write is in
    /// flight. `Later` when none is: the store was written by another (its commit will not be published here).
    pub(crate) fn wait(&self, epoch: u64) -> At {
        let mut slots = saman::lock(&self.slots);
        loop {
            match Published::at_in(&slots, epoch) {
                At::Later if self.inflight.load(Ordering::SeqCst) > 0 => {
                    slots = self
                        .cv
                        .wait(slots)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                other => return other,
            }
        }
    }

    /// The next value, from a batch that ended at EPOCH with EFFECTS: the current value with the batch's paths in its
    /// delta (tagged EPOCH), published as the new current one (the old one becomes the previous) when the epoch moved,
    /// else in place of the current one.
    pub(crate) fn publish(&self, epoch: u64, fx: &Effects) {
        let mut slots = saman::lock(&self.slots);
        let cur = Arc::clone(&slots.current);
        if fx.puts.is_empty() && fx.stamps.is_empty() && !fx.reset && epoch == cur.epoch {
            return;
        }
        let (base, mut delta) = if fx.reset {
            (Arc::new(Base::default()), Delta::new())
        } else {
            (Arc::clone(&cur.base), (*cur.delta).clone())
        };
        for (path, entry) in &fx.puts {
            delta.insert(
                Arc::from(path.as_str()),
                DeltaRow {
                    entry: entry.clone().map(Arc::new),
                    epoch,
                },
            );
        }
        for (path, blob, stat) in &fx.stamps {
            let held = match delta.get(path.as_str()) {
                Some(row) => row.entry.clone(),
                None => base.get(path).cloned().map(Arc::new),
            };
            if let Some(e) = held.filter(|e| e.blob == *blob) {
                let mut e = (*e).clone();
                e.stat = *stat;
                delta.insert(
                    Arc::from(path.as_str()),
                    DeltaRow {
                        entry: Some(Arc::new(e)),
                        epoch,
                    },
                );
            }
        }
        let next = Arc::new(Snapshot {
            epoch,
            view: cur.view,
            base,
            delta: Arc::new(delta),
        });
        if epoch > cur.epoch {
            slots.previous = Some(cur);
        }
        slots.current = next;
        self.cv.notify_all();
    }

    /// FOLD's base in place of the current one's, keeping the delta rows written after the fold's epoch. Nothing when
    /// the current base is not the one the fold was computed from (another fold or a reset came first).
    pub(crate) fn swap(&self, fold: &Fold) {
        let mut slots = saman::lock(&self.slots);
        let cur = Arc::clone(&slots.current);
        if !Arc::ptr_eq(&cur.base, &fold.from) {
            return;
        }
        let delta: Delta = cur
            .delta
            .iter()
            .filter(|(_, r)| r.epoch > fold.epoch)
            .map(|(p, r)| (Arc::clone(p), r.clone()))
            .collect();
        slots.current = Arc::new(Snapshot {
            epoch: cur.epoch,
            view: cur.view,
            base: Arc::clone(&fold.base),
            delta: Arc::new(delta),
        });
        self.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: D, pure.
    use super::*;

    // the file list is counted once for every snapshot that shares it, a fold's new list in its place, and none stays
    #[test]
    fn the_snapshots_say_the_bytes_of_their_file_list_once() {
        let entry = |i: u32| Entry {
            blob: format!("{i:040x}"),
            class: "code".into(),
            lang: "rust".into(),
            generated: false,
            parsed: true,
            size: 1,
            indexed: true,
            nid: Some(i),
            owed: false,
            stat: None,
        };
        let rows = (0..1_000)
            .map(|i| (format!("src/f{i:04}.rs"), entry(i)))
            .collect();
        let before = kept_snapshot_bytes();
        let held = || kept_snapshot_bytes() - before;
        let kept = Published::new(Snapshot::new(1, View::Base, Base::build(rows)));
        let one = held();
        assert!(one >= 1_000 * (40 + 12), "{one}");
        let mut fx = Effects::default();
        fx.put("src/f0000.rs".into(), Some(entry(0)));
        kept.publish(2, &fx);
        let reader = kept.current();
        assert_eq!(held(), one, "three snapshots, one list");
        kept.swap(&reader.fold());
        assert!(
            held() > one,
            "a reader and the snapshot before hold the old list"
        );
        drop(reader);
        drop(kept);
        assert_eq!(held(), 0);
    }
}
