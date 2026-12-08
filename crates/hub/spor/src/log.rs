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

use skra::{DocId, Event, EventId, Record, Segment, Snapshot};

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
}

fn damaged(dir: &Path, why: &str) -> villa::Error {
    villa::Error::invalid(format!(
        "a stream's log is damaged ({why}); it is not cut: {}",
        dir.display()
    ))
}

/// The numbers of the segment files in `dir`, ascending.
fn numbers(dir: &Path) -> villa::Result<Vec<u32>> {
    let rd = match std::fs::read_dir(dir) {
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

impl Log {
    /// The log in `dir` as its last commit holds it.
    pub(crate) fn load(dir: &Path, committed: (u32, u64), seg_max: u32) -> villa::Result<Log> {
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
        };
        let nums = numbers(dir)?;
        for n in nums.iter().filter(|n| **n > committed.0) {
            std::fs::remove_file(dir.join(seg_name(*n)))?;
        }
        log.cut_to_commit()?;
        for n in nums.into_iter().filter(|n| *n <= committed.0) {
            log.read_segment(n)?;
        }
        Ok(log)
    }

    /// The active segment's file as the last commit holds it: the bytes after it are cut.
    fn cut_to_commit(&self) -> villa::Result<()> {
        let path = self.dir.join(seg_name(self.committed.0));
        let len = match std::fs::metadata(&path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.into()),
        };
        if len < self.committed.1 {
            return Err(damaged(&self.dir, "a segment is shorter than its commit"));
        }
        if len > self.committed.1 {
            let f = eitri::open_append(&path, Some(0o600))?;
            f.set_len(self.committed.1)?;
            f.sync_data()?;
        }
        Ok(())
    }

    fn read_segment(&mut self, n: u32) -> villa::Result<()> {
        let name = seg_name(n);
        let len = std::fs::metadata(self.dir.join(&name))?.len();
        let mut records = Segment::reader(&self.dir, &name, 0);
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
    fn ensure(&mut self) -> villa::Result<()> {
        if self.active.is_none() {
            std::fs::create_dir_all(&self.dir)?;
            self.active = Some(Segment::open(&self.dir, &seg_name(self.active_num))?);
        }
        Ok(())
    }

    /// Drops what a write staged and no commit holds: the segments after the commit's, and the bytes after its length.
    fn discard_staged(&mut self) -> villa::Result<()> {
        self.active = None;
        for n in numbers(&self.dir)?
            .into_iter()
            .filter(|n| *n > self.committed.0)
        {
            std::fs::remove_file(self.dir.join(seg_name(n)))?;
        }
        self.active_num = self.committed.0;
        self.cut_to_commit()?;
        self.dirty = false;
        Ok(())
    }

    /// Appends `evs` as one batch to the log's files and syncs them. Nothing counts until [`Log::commit`].
    pub(crate) fn write(&mut self, evs: &[Arc<Event>]) -> villa::Result<Written> {
        if self.dirty {
            self.discard_staged()?;
        }
        self.ensure()?;
        let full = self
            .segs
            .last()
            .is_some_and(|m| m.num == self.active_num && m.count >= self.seg_max);
        if full {
            self.active_num += 1;
            self.active = Some(Segment::open(&self.dir, &seg_name(self.active_num))?);
        }
        let Some(seg) = self.active.as_ref() else {
            return Err(villa::Error::internal("the active segment is not open"));
        };
        let mut docs: Vec<(DocId, u32, u32, u64)> = Vec::new();
        for ev in evs {
            let off = seg.append(&Record::Event((**ev).clone()))?;
            if let Some(doc) = crate::doc_of(&ev.op) {
                match docs.iter_mut().find(|d| d.0 == doc) {
                    Some(d) => d.1 += 1,
                    None => docs.push((doc, 1, self.active_num, off)),
                }
            }
        }
        seg.sync()?;
        self.dirty = true;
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
        self.committed = (w.seg, w.end);
        self.dirty = false;
    }

    /// What the last commit holds: the active segment's number and length.
    pub(crate) fn committed(&self) -> (u32, u64) {
        self.committed
    }

    /// The segment files' paths, in order.
    pub(crate) fn files(&self) -> villa::Result<Vec<PathBuf>> {
        Ok(numbers(&self.dir)?
            .into_iter()
            .map(|n| self.dir.join(seg_name(n)))
            .collect())
    }

    /// Folds the events of the first `k` segments into `snapshot`: the snapshot is written (atomically) as the whole file
    /// of segment `k - 1`, then the files before it go. Never the last segment: the active one stays as it is. The bytes
    /// freed.
    pub(crate) fn fold(&mut self, k: usize, snapshot: Snapshot) -> villa::Result<u64> {
        if k == 0 || k >= self.segs.len() {
            return Err(villa::Error::internal(
                "a fold of no segment, or of the active one",
            ));
        }
        let folded: usize = self.segs[..k].iter().map(|m| m.count as usize).sum();
        let mut before = 0;
        for m in &self.segs[..k] {
            before += std::fs::metadata(self.dir.join(seg_name(m.num)))?.len();
        }
        let mut payload = Vec::new();
        skra::encode(&Record::Snapshot(snapshot.clone()), &mut payload);
        let mut bytes = Vec::with_capacity(payload.len() + skra::FRAME);
        skra::frame(&payload, &mut bytes);
        let keep = self.segs[k - 1].num;
        eitri::fs::write_mode(self.dir.join(seg_name(keep)), &bytes, 0o600)?;
        for m in &self.segs[..k - 1] {
            std::fs::remove_file(self.dir.join(seg_name(m.num)))?;
        }
        let gone: Vec<Arc<Event>> = self.events.drain(..folded).collect();
        for ev in gone {
            self.known.remove(&ev.id);
        }
        self.segs.drain(..k - 1);
        if let Some(m) = self.segs.first_mut() {
            m.count = 0;
        }
        self.snapshot = Some(snapshot);
        Ok(before.saturating_sub(bytes.len() as u64))
    }

    /// Every record of every segment file made again by `f`, which says what to do with each: used by redaction. A file
    /// with no changed record is not written. The active segment is closed (the file may be replaced); what the files hold
    /// is read again into the log. The new commit and the changed records' counts: `(events, snapshots)`.
    pub(crate) fn rewrite(
        &mut self,
        mut f: impl FnMut(&mut Record) -> Rw,
    ) -> villa::Result<((u32, u64), (u32, u32))> {
        let (mut events_changed, mut snapshots_changed) = (0u32, 0u32);
        self.active = None;
        self.dirty = false;
        let mut events: Vec<Arc<Event>> = Vec::with_capacity(self.events.len());
        let mut snapshot = self.snapshot.clone();
        for m in &self.segs {
            let name = seg_name(m.num);
            let mut out = Vec::new();
            let mut any = false;
            for item in Segment::reader(&self.dir, &name, 0) {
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
                    | Record::End => {}
                }
                skra::frame(&payload, &mut out);
            }
            if any {
                eitri::fs::write_mode(self.dir.join(&name), &out, 0o600)?;
            }
            if m.num == self.committed.0 {
                self.committed.1 = std::fs::metadata(self.dir.join(&name))?.len();
            }
        }
        self.events = events;
        self.snapshot = snapshot;
        Ok((self.committed, (events_changed, snapshots_changed)))
    }

    /// Where each document's first event is in the files, for the index: `(doc, events, segment, offset)`.
    pub(crate) fn index(&self) -> villa::Result<Vec<(DocId, u32, u32, u64)>> {
        let mut docs: Vec<(DocId, u32, u32, u64)> = Vec::new();
        for m in &self.segs {
            for item in Segment::reader(&self.dir, &seg_name(m.num), 0) {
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
pub(crate) fn dir_bytes(dir: &Path) -> villa::Result<u64> {
    let mut n = 0;
    for num in numbers(dir)? {
        n += std::fs::metadata(dir.join(seg_name(num)))?.len();
    }
    Ok(n)
}
