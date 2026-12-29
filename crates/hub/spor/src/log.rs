//! One stream's own log: a folder of rolling segment files `events.NNNN.seg`, each a run of framed `skra` records.
//!
//! - A segment rolls after `seg_max` events, and only before a batch, so a batch is never in two segments.
//! - What a commit holds is `(segment, length)`: a restart deletes the segments after it and cuts the last one to its
//!   length (bytes of a batch that was staged and never committed). A file that is shorter than its commit, or that has
//!   a record that does not frame or decode, is refused: the log never cuts what was committed.
//! - A `Snapshot` record is a reset: what comes before it in the logical list is folded into it (compaction).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use skra::{DocId, Event, EventId, Op, Record, Segment, Snapshot};

/// The name of segment `n`.
pub(crate) fn seg_name(n: u32) -> String {
    format!("events.{n:04}.seg")
}

/// A segment and how many events of the log are in it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SegMeta {
    pub num: u32,
    pub count: u32,
}

/// What a write put in the segment files, for the transaction that makes it count.
#[derive(Clone, Debug)]
pub(crate) struct Written {
    pub seg: u32,
    pub end: u64,
    /// `(doc, events of the batch, segment, offset of the first)` for each document the batch changed.
    pub docs: Vec<(DocId, u32, u32, u64)>,
}

/// About how many bytes SNAPSHOT and EVENTS hold, with their ids and the pointers to them.
fn held(snapshot: Option<&Snapshot>, events: &[Arc<Event>]) -> u64 {
    let of = |e: &Arc<Event>| {
        let text = match &e.op {
            Op::Insert { text, .. } | Op::Delete { text, .. } => text.len(),
            _ => 0,
        };
        size_of::<Arc<Event>>()
            + size_of::<Event>()
            + e.parents.0.len() * size_of::<EventId>()
            + size_of::<EventId>()
            + text
    };
    let docs = snapshot
        .iter()
        .flat_map(|s| s.docs.iter())
        .map(|d| d.3.len());
    (events.iter().map(of).sum::<usize>() + docs.sum::<usize>()) as u64
}

pub(crate) struct Log {
    dir: PathBuf,
    pub(crate) seg_max: u32,
    active: Option<Segment>,
    active_num: u32,
    /// The segments in order, each with its events.
    pub(crate) segs: Vec<SegMeta>,
    /// The log's own events after its snapshot, in log order.
    pub(crate) events: Vec<Arc<Event>>,
    pub(crate) snapshot: Option<Snapshot>,
    /// The ids of `events`.
    pub(crate) known: HashSet<EventId>,
    /// What the last commit held.
    committed: (u32, u64),
    /// Bytes were written that no commit holds yet.
    dirty: bool,
    /// What `events` and `snapshot` hold ([`held`]).
    pub(crate) bytes: u64,
}

fn damaged(dir: &Path, why: &str) -> villa::Error {
    villa::Error::invalid(format!(
        "a stream's log is damaged ({why}); it is not cut: {}",
        dir.display()
    ))
}

/// The log's own events as they would be if the `.new` files of segments `news` took the place of the segment files: what a
/// compaction or rewrite that crashed would have committed. Reads only.
fn events_with_new(
    b: &saman::Blocking,
    dir: &Path,
    last: u32,
    news: &[u32],
) -> villa::Result<Vec<Arc<Event>>> {
    let mut events: Vec<Arc<Event>> = Vec::new();
    for n in numbers(b, dir)?.into_iter().filter(|n| *n <= last) {
        let name = if news.contains(&n) {
            new_name(n)
        } else {
            seg_name(n)
        };
        for item in Segment::reader(b, dir, &name, 0) {
            match item?.1 {
                Record::Event(ev) => events.push(Arc::new(ev)),
                Record::Snapshot(_) => events.clear(),
                _ => {}
            }
        }
    }
    Ok(events)
}

/// The numbers of the segment files in `dir`, ascending.
fn numbers(b: &saman::Blocking, dir: &Path) -> villa::Result<Vec<u32>> {
    let rd = match eitri::fs::read_dir(b, dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for e in rd {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(n) = name
            .strip_prefix("events.")
            .and_then(|r| r.strip_suffix(".seg"))
            .and_then(|r| r.parse::<u32>().ok())
        {
            out.push(n);
        }
    }
    out.sort_unstable();
    Ok(out)
}

/// The name a segment's new file has until the transaction that makes it count has committed.
fn new_name(n: u32) -> String {
    format!("{}.new", seg_name(n))
}

/// The numbers of the segments that have a new file (`events.NNNN.seg.new`) in `dir`, ascending.
fn new_files(b: &saman::Blocking, dir: &Path) -> villa::Result<Vec<u32>> {
    let rd = match eitri::fs::read_dir(b, dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for e in rd {
        let name = e?.file_name().to_string_lossy().into_owned();
        if let Some(n) = name
            .strip_prefix("events.")
            .and_then(|r| r.strip_suffix(".seg.new"))
            .and_then(|r| r.parse::<u32>().ok())
        {
            out.push(n);
        }
    }
    out.sort_unstable();
    Ok(out)
}

/// What a compaction or a rewrite has made ready, and changed nothing else: its new segment files are under their
/// temporary names. The store commits its transaction, then [`Log::apply`] puts the files in place and the new state in
/// the log; a crash before the commit leaves the old log whole (spec 4.7.1).
pub(crate) struct Prepared {
    /// Segments whose `.new` file takes the place of the segment file.
    renames: Vec<u32>,
    /// Old segment files that go once the renames are done.
    removes: Vec<u32>,
    segs: Vec<SegMeta>,
    events: Vec<Arc<Event>>,
    snapshot: Option<Snapshot>,
    committed: (u32, u64),
}

impl Prepared {
    /// What the last commit will hold: the active segment's number and length.
    pub(crate) fn committed(&self) -> (u32, u64) {
        self.committed
    }

    /// The events the log will hold, in order.
    pub(crate) fn events(&self) -> &[Arc<Event>] {
        &self.events
    }
}

impl Log {
    /// The log in `dir` as its last commit holds it. When a compaction or redaction left new segment files (`.new`), they
    /// count if `new_holds` says the seals of the commit are over the events they give, and they are removed if not: the
    /// seals are committed in the same transaction that makes the files count, so they say which side of it the crash was.
    pub(crate) fn load(
        b: &saman::Blocking,
        dir: &Path,
        committed: (u32, u64),
        seg_max: u32,
        new_holds: &dyn Fn(&[Arc<Event>]) -> villa::Result<bool>,
    ) -> villa::Result<Log> {
        let news = new_files(b, dir)?;
        if !news.is_empty() {
            let candidate = events_with_new(b, dir, committed.0, &news)?;
            let take_new = new_holds(&candidate)?;
            for n in &news {
                if take_new {
                    eitri::fs::rename(b, dir.join(new_name(*n)), dir.join(seg_name(*n)))?;
                } else {
                    eitri::fs::remove_file(b, dir.join(new_name(*n)))?;
                }
            }
        }
        let mut log = Log {
            dir: dir.to_path_buf(),
            seg_max,
            active: None,
            active_num: committed.0,
            segs: Vec::new(),
            events: Vec::new(),
            snapshot: None,
            known: HashSet::new(),
            committed,
            dirty: false,
            bytes: 0,
        };
        let nums = numbers(b, dir)?;
        for n in nums.iter().filter(|n| **n > committed.0) {
            eitri::fs::remove_file(b, dir.join(seg_name(*n)))?;
        }
        log.cut_to_commit(b)?;
        let kept: Vec<u32> = nums.into_iter().filter(|n| *n <= committed.0).collect();
        for n in &kept {
            log.read_segment(b, *n)?;
        }
        // a compaction that the crash stopped before it removed the segments its snapshot replaces
        if let Some(first) = log.segs.first().map(|m| m.num) {
            for n in kept.iter().filter(|n| **n < first) {
                eitri::fs::remove_file(b, dir.join(seg_name(*n)))?;
            }
        }
        log.bytes = held(log.snapshot.as_ref(), &log.events);
        Ok(log)
    }

    /// The active segment's file as the last commit holds it: the bytes after it are cut.
    fn cut_to_commit(&self, b: &saman::Blocking) -> villa::Result<()> {
        let path = self.dir.join(seg_name(self.committed.0));
        let len = match eitri::fs::metadata(b, &path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.into()),
        };
        if len < self.committed.1 {
            return Err(damaged(&self.dir, "a segment is shorter than its commit"));
        }
        if len > self.committed.1 {
            let f = eitri::open_append(b, &path, Some(0o600))?;
            f.set_len(self.committed.1)?;
            eitri::sync::data(b, &f)?;
        }
        Ok(())
    }

    fn read_segment(&mut self, b: &saman::Blocking, n: u32) -> villa::Result<()> {
        let name = seg_name(n);
        let len = eitri::fs::metadata(b, self.dir.join(&name))?.len();
        let mut records = Segment::reader(b, &self.dir, &name, 0);
        let mut count = 0u32;
        for item in records.by_ref() {
            match item? {
                (_, Record::Event(ev)) => {
                    self.known.insert(ev.id);
                    self.events.push(Arc::new(ev));
                    count += 1;
                }
                (_, Record::Snapshot(s)) => {
                    self.events.clear();
                    self.known.clear();
                    self.segs.clear();
                    self.snapshot = Some(s);
                    count = 0;
                }
                (
                    _,
                    Record::Seal(_)
                    | Record::Saved { .. }
                    | Record::Applied(_)
                    | Record::Saving { .. }
                    | Record::Base { .. }
                    | Record::Disk(_)
                    | Record::Step(_)
                    | Record::Text { .. }
                    | Record::Whole(_)
                    | Record::End,
                ) => {}
            }
        }
        if records.next_offset() != len {
            return Err(damaged(&self.dir, "a record does not frame"));
        }
        self.segs.push(SegMeta { num: n, count });
        Ok(())
    }

    /// Opens the active segment (making the folder) when it is not open.
    fn ensure(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        if self.active.is_none() {
            eitri::fs::create_dir_all(b, &self.dir)?;
            self.active = Some(Segment::open(b, &self.dir, &seg_name(self.active_num))?);
        }
        Ok(())
    }

    /// Drops what a write staged and no commit holds: the segments after the commit's, and the bytes after its length.
    fn discard_staged(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        self.active = None;
        for n in numbers(b, &self.dir)?
            .into_iter()
            .filter(|n| *n > self.committed.0)
        {
            eitri::fs::remove_file(b, self.dir.join(seg_name(n)))?;
        }
        self.active_num = self.committed.0;
        self.cut_to_commit(b)?;
        self.dirty = false;
        Ok(())
    }

    /// Appends `evs` as one batch to the log's files and syncs them. Nothing counts until [`Log::commit`].
    ///
    /// `dirty` is set before the first byte goes out: whatever fails after that, the next write cleans up what this one
    /// staged first (a test's `fail_after_first` makes it stop after its first event, with that event on disk).
    pub(crate) fn write(
        &mut self,
        b: &saman::Blocking,
        evs: &[Arc<Event>],
        fail_after_first: bool,
    ) -> villa::Result<Written> {
        if self.dirty {
            self.discard_staged(b)?;
        }
        self.ensure(b)?;
        self.dirty = true;
        let full = self
            .segs
            .last()
            .is_some_and(|m| m.num == self.active_num && m.count >= self.seg_max);
        if full {
            self.active_num += 1;
            self.active = Some(Segment::open(b, &self.dir, &seg_name(self.active_num))?);
        }
        let Some(seg) = self.active.as_ref() else {
            return Err(villa::Error::internal("the active segment is not open"));
        };
        let mut docs: Vec<(DocId, u32, u32, u64)> = Vec::new();
        for ev in evs {
            let off = seg.append(&Record::Event((**ev).clone()))?;
            if fail_after_first {
                seg.sync(b)?;
                return Err(villa::Error::io(
                    "injected crash: a write stopped after its first event",
                ));
            }
            if let Some(doc) = crate::doc_of(&ev.op) {
                match docs.iter_mut().find(|d| d.0 == doc) {
                    Some(d) => d.1 += 1,
                    None => docs.push((doc, 1, self.active_num, off)),
                }
            }
        }
        seg.sync(b)?;
        Ok(Written {
            seg: self.active_num,
            end: seg.next_offset(),
            docs,
        })
    }

    /// The batch `w` wrote is committed: its events are the log's.
    pub(crate) fn commit(&mut self, w: &Written, evs: &[Arc<Event>]) {
        if self.segs.last().is_none_or(|m| m.num != w.seg) {
            self.segs.push(SegMeta {
                num: w.seg,
                count: 0,
            });
        }
        if let Some(m) = self.segs.last_mut() {
            m.count += u32::try_from(evs.len()).unwrap_or(u32::MAX);
        }
        for ev in evs {
            self.known.insert(ev.id);
            self.events.push(ev.clone());
        }
        self.bytes += held(None, evs);
        self.committed = (w.seg, w.end);
        self.dirty = false;
    }

    /// Bytes were staged that no commit holds yet.
    pub(crate) fn staged(&self) -> bool {
        self.dirty
    }

    /// What the last commit holds: the active segment's number and length.
    pub(crate) fn committed(&self) -> (u32, u64) {
        self.committed
    }

    /// The segment files' paths, in order.
    pub(crate) fn files(&self, b: &saman::Blocking) -> villa::Result<Vec<PathBuf>> {
        Ok(numbers(b, &self.dir)?
            .into_iter()
            .map(|n| self.dir.join(seg_name(n)))
            .collect())
    }

    /// Makes ready the fold of the events of the first `k` segments into `snapshot`: the snapshot is written as the new file
    /// of segment `k - 1` (under its temporary name), and the files before it will go. Never the last segment: the active
    /// one stays as it is. Nothing else changes until [`Log::apply`], after the store's commit. The bytes it will free.
    pub(crate) fn fold_prepare(
        &self,
        b: &saman::Blocking,
        k: usize,
        snapshot: Snapshot,
    ) -> villa::Result<(Prepared, u64)> {
        if k == 0 || k >= self.segs.len() {
            return Err(villa::Error::internal(
                "a fold of no segment, or of the active one",
            ));
        }
        let folded: usize = self.segs[..k].iter().map(|m| m.count as usize).sum();
        let mut before = 0;
        for m in &self.segs[..k] {
            before += eitri::fs::metadata(b, self.dir.join(seg_name(m.num)))?.len();
        }
        let mut payload = Vec::new();
        skra::encode(&Record::Snapshot(snapshot.clone()), &mut payload);
        let mut bytes = Vec::with_capacity(payload.len() + skra::FRAME);
        skra::frame(&payload, &mut bytes);
        let keep = self.segs[k - 1].num;
        eitri::fs::write_mode(b, self.dir.join(new_name(keep)), &bytes, 0o600)?;
        let mut segs = self.segs[k - 1..].to_vec();
        if let Some(m) = segs.first_mut() {
            m.count = 0;
        }
        let prepared = Prepared {
            renames: vec![keep],
            removes: self.segs[..k - 1].iter().map(|m| m.num).collect(),
            segs,
            events: self.events[folded..].to_vec(),
            snapshot: Some(snapshot),
            committed: self.committed,
        };
        Ok((prepared, before.saturating_sub(bytes.len() as u64)))
    }

    /// Makes ready every record of every segment file made again by `f`, which says what to do with each: used by
    /// redaction. A segment with a changed record gets a new file under its temporary name; the others are not touched.
    /// Nothing else changes until [`Log::apply`]. The changed records' counts: `(events, snapshots)`.
    pub(crate) fn rewrite_prepare(
        &self,
        b: &saman::Blocking,
        mut f: impl FnMut(&mut Record) -> Rw,
    ) -> villa::Result<(Prepared, (u32, u32))> {
        let (mut events_changed, mut snapshots_changed) = (0u32, 0u32);
        let mut events: Vec<Arc<Event>> = Vec::with_capacity(self.events.len());
        let mut snapshot = self.snapshot.clone();
        let mut committed = self.committed;
        let mut renames = Vec::new();
        for m in &self.segs {
            let name = seg_name(m.num);
            let mut out = Vec::new();
            let mut any = false;
            for item in Segment::reader(b, &self.dir, &name, 0) {
                let (_, mut rec) = item?;
                let what = f(&mut rec);
                let mut payload = Vec::new();
                skra::encode(&rec, &mut payload);
                if what == Rw::Redact && skra::redact_payload(&mut payload) {
                    rec = skra::decode(&payload)?;
                }
                if what != Rw::Keep {
                    any = true;
                    match rec {
                        Record::Event(_) => events_changed += 1,
                        Record::Snapshot(_) => snapshots_changed += 1,
                        Record::Seal(_)
                        | Record::Saved { .. }
                        | Record::Applied(_)
                        | Record::Saving { .. }
                        | Record::Base { .. }
                        | Record::Disk(_)
                        | Record::Step(_)
                        | Record::Text { .. }
                        | Record::Whole(_)
                        | Record::End => {}
                    }
                }
                match &rec {
                    Record::Event(ev) => events.push(Arc::new(ev.clone())),
                    Record::Snapshot(s) => snapshot = Some(s.clone()),
                    Record::Seal(_)
                    | Record::Saved { .. }
                    | Record::Applied(_)
                    | Record::Saving { .. }
                    | Record::Base { .. }
                    | Record::Disk(_)
                    | Record::Step(_)
                    | Record::Text { .. }
                    | Record::Whole(_)
                    | Record::End => {}
                }
                skra::frame(&payload, &mut out);
            }
            if any {
                eitri::fs::write_mode(b, self.dir.join(new_name(m.num)), &out, 0o600)?;
                renames.push(m.num);
                if m.num == committed.0 {
                    committed.1 = out.len() as u64;
                }
            }
        }
        let prepared = Prepared {
            renames,
            removes: Vec::new(),
            segs: self.segs.clone(),
            events,
            snapshot,
            committed,
        };
        Ok((prepared, (events_changed, snapshots_changed)))
    }

    /// The store has committed what `p` made ready: the new files take their place, the old ones go, and the log holds the
    /// new state. `stop_mid` (a test) stops after the first rename, as a crash would. A crash anywhere in here is finished
    /// by [`Log::load`] at the next start.
    pub(crate) fn apply(
        &mut self,
        b: &saman::Blocking,
        p: Prepared,
        stop_mid: bool,
    ) -> villa::Result<()> {
        self.active = None;
        self.dirty = false;
        for (i, n) in p.renames.iter().enumerate() {
            eitri::fs::rename(b, self.dir.join(new_name(*n)), self.dir.join(seg_name(*n)))?;
            if stop_mid && i == 0 {
                return Err(villa::Error::io(
                    "injected crash: the renames stopped after the first",
                ));
            }
        }
        for n in &p.removes {
            eitri::fs::remove_file(b, self.dir.join(seg_name(*n)))?;
        }
        self.known = p.events.iter().map(|e| e.id).collect();
        self.bytes = held(p.snapshot.as_ref(), &p.events);
        self.events = p.events;
        self.segs = p.segs;
        self.snapshot = p.snapshot;
        self.committed = p.committed;
        Ok(())
    }

    /// The commit of what `p` made ready failed: its new files are removed, and the log is as it was.
    pub(crate) fn discard(&self, b: &saman::Blocking, p: &Prepared) -> villa::Result<()> {
        for n in &p.renames {
            match eitri::fs::remove_file(b, self.dir.join(new_name(*n))) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Where each document's first event is in the files as `p` will leave them (its new files read where there are any),
    /// for the index: `(doc, events, segment, offset)`.
    pub(crate) fn index_after(
        &self,
        b: &saman::Blocking,
        p: &Prepared,
    ) -> villa::Result<Vec<(DocId, u32, u32, u64)>> {
        let mut docs: Vec<(DocId, u32, u32, u64)> = Vec::new();
        for m in &p.segs {
            let name = if p.renames.contains(&m.num) {
                new_name(m.num)
            } else {
                seg_name(m.num)
            };
            for item in Segment::reader(b, &self.dir, &name, 0) {
                let (off, rec) = item?;
                if let Record::Event(ev) = rec
                    && let Some(doc) = crate::doc_of(&ev.op)
                {
                    match docs.iter_mut().find(|d| d.0 == doc) {
                        Some(d) => d.1 += 1,
                        None => docs.push((doc, 1, m.num, off)),
                    }
                }
            }
        }
        Ok(docs)
    }
}

/// What a rewrite does with a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rw {
    /// Leave it as it is.
    Keep,
    /// The closure changed the record: write it again.
    Changed,
    /// Zero the record's text in place and mark it redacted.
    Redact,
}

/// The bytes of the segment files in `dir`.
pub(crate) fn dir_bytes(b: &saman::Blocking, dir: &Path) -> villa::Result<u64> {
    let mut n = 0;
    for num in numbers(b, dir)? {
        n += eitri::fs::metadata(b, dir.join(seg_name(num)))?.len();
    }
    Ok(n)
}
