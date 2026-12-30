//! The editor's per-document journal: `<root>/<doc as 16 hex digits>/NNNN.seg`, a run of segments.
//!
//! **One writer:** only the editor writes, rotates and removes its journal. The hub only reads it (`read_from`) and
//! records the position it took in its own store. A restart restores unsaved text from the journal alone (spec 4.7.1).
//!
//! The records are, in the order they happened: `Event` and `Step` (local edits; a reader gets a step as its events),
//! `Applied` (an event from the bus that the buffer took), `Base` and `Text` (what the edits after them stand on: its hash,
//! and the text itself), `Disk` (another text that the file got and the document took), `Saving` (a save is about to
//! replace the file), `Saved` (the file holds the text up to an event) and `End`, the last record of a segment the writer
//! has left. A reader moves past a segment at its `End`, or when the next segment has a record: the syncer writes in
//! order, so the writer has left the one before it then.
//!
//! A segment that could not be written (a full disk) has **failed**: it is left as it is. The writer goes on in the next
//! one, whose first record is `Whole`, the document's whole text ([`Journal::start_again`]): no event before it is
//! needed. The syncer makes that file and writes the text, so the caller never waits.
//!
//! `append` never waits on the disk or on a reader (it hands the frame to the syncer thread); a reader that holds the
//! file open and reads nothing costs the writer nothing. A journal can also be opened so ([`Journal::open_later`]): the
//! syncer makes the folder, takes the lock and copies the text.
//!
//! **What stays after a save** is for [`Journal::settle`]: a file whose text may be kept has it in the journal again, and
//! the segments before it go. A file that the deny list names or git ignores is **private**: a new segment with no text
//! is on the disk first, and then all the others go. The next edit writes the text that it stands on again, so what is not
//! saved can always be built.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::event::{
    Disk, DiskRecord, DocId, Event, EventId, GitAtWork, Head, Op, Record, Whole, WriterId,
    content_hash, content_hash_of,
};
use crate::segment::{Segment, Told, Trouble, has_boundary};
use crate::step::{Step, StepEdit};
use crate::syncer;

/// A segment is full at this many bytes; the next record starts the next segment.
pub const SEGMENT_BYTES: u64 = 8 << 20;

/// A position in a journal: a segment number and a byte offset in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JournalPos {
    pub segment: u32,
    pub offset: u64,
}

/// A save writes the text to the journal again when it has at most this many bytes, or when at least as many bytes were
/// typed since the last time: a large file is not copied at each save.
const TEXT_ALWAYS: usize = 64 << 10;
/// After this many saves the text is written again also when it is large: a segment can go only when no text before it is
/// needed, and each save starts one.
const SAVES_WITH_NO_TEXT: u32 = 32;

/// Gives the bytes of a text, off the thread that asks for them.
pub type TextOf = Box<dyn FnOnce() -> villa::Result<Vec<u8>> + Send>;

pub(crate) fn now_ms() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The text that the next edits stand on, which the journal has not: written before the first of them.
struct Owed {
    doc: DocId,
    hash: [u8; 32],
    text: TextOf,
}

struct Cur {
    num: u32,
    seg: Segment,
    /// The bytes typed since the last `Text` record; not known in a journal that was opened again.
    typed: Option<usize>,
    /// The saves since the last `Text` record.
    saves: u32,
    /// The document's file, by the last `Base` of this writer.
    path: Option<PathBuf>,
    /// The git head that the next records are made at.
    head: Option<Head>,
    /// The last event that this writer queued.
    last: Option<EventId>,
    owed: Option<Owed>,
    /// How many times this writer started again ([`Journal::start_again`]).
    starts: u32,
    /// What the last start is there to end, until its text is on the disk.
    was: Option<Trouble>,
    /// [`Journal::settle`] did its work, and nothing was written since.
    settled: bool,
}

impl Cur {
    fn new(num: u32, seg: Segment) -> Cur {
        Cur {
            num,
            seg,
            typed: None,
            saves: 0,
            path: None,
            head: None,
            last: None,
            owed: None,
            starts: 0,
            was: None,
            settled: false,
        }
    }

    /// The `Text` record of `doc`: what the next events stand on.
    fn text(&mut self, doc: DocId, text: TextOf) -> villa::Result<()> {
        let path = self.path.clone();
        self.seg.append_made(move |_| {
            let text = text()?;
            Ok(Record::Text { doc, path, text })
        })?;
        self.typed = Some(0);
        self.saves = 0;
        self.owed = None;
        Ok(())
    }
}

/// What a journal starts again with ([`Journal::start_again`]): a [`Whole`] whose text is made off the caller's thread.
pub struct Start {
    pub doc: DocId,
    pub path: Option<PathBuf>,
    pub file: Option<[u8; 32]>,
    pub upto: Option<EventId>,
    pub seqs: Vec<(WriterId, u64)>,
    pub text: TextOf,
    /// The trouble that kept the journal from opening before.
    pub was: Option<Trouble>,
}

/// What a look at the folder of a journal found ([`Journal::probe`]), for an open that does not wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    /// The number of the next segment.
    next: u32,
}

/// What the first edits of a journal stand on ([`Journal::open_later`]).
pub struct Begin {
    pub path: Option<PathBuf>,
    /// The hash of `text`.
    pub hash: [u8; 32],
    pub text: TextOf,
    pub head: Option<Head>,
}

/// What a journal may keep of a file with nothing unsaved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// Its text: a normal file.
    Text,
    /// Nothing of its text: the deny list names it, or git ignores it.
    Nothing,
    /// Nobody could say which: no text is written, and nothing is removed.
    NotKnown,
}

/// What becomes of the text of the user that a journal set aside ([`Unsaved::aside`]) when its history takes the rest
/// ([`Journal::hand_over`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aside {
    /// It is nowhere else, so the journal stays as it is.
    Stays,
    /// It goes: the user said so.
    Goes,
}

/// A document whose file has all of its text ([`Journal::settle`]).
pub struct Settled {
    pub doc: DocId,
    pub path: Option<PathBuf>,
    /// The last event of the document.
    pub upto: Option<EventId>,
    pub seqs: Vec<(WriterId, u64)>,
    /// The journal has the save point of `upto`. Without it the steps since the last one took each other back.
    pub saved: bool,
    /// The hash and the length of the text, and the text.
    pub hash: [u8; 32],
    pub len: usize,
    pub text: TextOf,
}

pub struct Journal {
    dir: PathBuf,
    /// The segment being written. Locked for a short look or change, never across a disk step.
    cur: Mutex<Cur>,
    /// The writers' steps that span more than one change of `cur` (an append that may rotate, a save point and its
    /// rotation): one at a time, so the order of the records and the segment numbers stay as the steps ran.
    step: saman::Serial,
    told: OnceLock<Told>,
    /// The segment that the syncer makes first, when it opens the journal.
    later: Option<u32>,
    /// The journal's lock for as long as this writer lives: another process that opens it is refused. The syncer sets it
    /// for a journal that it opens.
    _lock: Arc<OnceLock<Held>>,
}

/// The journal folders this process holds, each with its locked file and how many writers use it. One process may open a
/// journal again while an older writer of it lives (a restore of an open document): they share the lock. A second process
/// is refused by the file lock (`flock` belongs to the open file, so another open of the file in this process is refused too,
/// which is why the share is kept here). Taken and released under the one mutex, so no reopen meets a lock that is closing.
static HELD: Mutex<BTreeMap<PathBuf, (usize, eitri::LockFile)>> = Mutex::new(BTreeMap::new());

/// The step of taking a share ([`Held::take`]): the open and the lock of a journal's file, one taker at a time.
static TAKING: saman::Serial = saman::Serial::new();

/// How many shares were taken: whether someone opened a journal since a look ([`Journal::forget_left`]).
static TAKES: AtomicU64 = AtomicU64::new(0);

struct Held {
    dir: PathBuf,
}

impl Held {
    /// The share of the lock on `dir`. The open and the lock of the file are one step at a time (`TAKING`), and the map is
    /// locked only to read or change it: a taker never waits on the disk with the map held, and no two takers both open
    /// the file.
    fn take(b: &saman::Blocking, dir: &Path) -> villa::Result<Held> {
        let _turn = TAKING.enter(b);
        TAKES.fetch_add(1, Ordering::AcqRel);
        let held = || Held {
            dir: dir.to_path_buf(),
        };
        if let Some((n, _)) = saman::lock(&HELD).get_mut(dir) {
            *n += 1;
            return Ok(held());
        }
        let file = eitri::open_lock(b, &dir.join("lock"), 0o600)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(villa::Error::conflict(format!(
                    "another process writes the journal {}",
                    dir.display()
                )));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        saman::lock(&HELD).insert(dir.to_path_buf(), (1, file));
        Ok(held())
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut held = saman::lock(&HELD);
        if let Some((n, _)) = held.get_mut(&self.dir) {
            *n -= 1;
            if *n == 0 {
                held.remove(&self.dir);
            }
        }
    }
}

impl std::fmt::Debug for Journal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Journal").field("dir", &self.dir).finish()
    }
}

/// The document id of a file: a hash (FNV-1a, 64 bits) of its path, so the same file has the same id (and the same journal)
/// after a restart. The editor and the hub both call this; the hub's stream assigns its own ids when the document joins one.
pub fn doc_id_of(path: &Path) -> DocId {
    use std::os::unix::ffi::OsStrExt;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.as_os_str().as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    DocId(h)
}

/// What the name of the folder of a journal that was moved out of the way has after the document's id.
const DAMAGED: &str = ".damaged-";

fn doc_dir(root: &Path, doc: DocId) -> PathBuf {
    root.join(format!("{:016x}", doc.0))
}

fn seg_name(n: u32) -> String {
    format!("{n:04}.seg")
}

/// The numbers of the segments in `dir`, ascending (a missing folder has none).
fn segments_in(b: &saman::Blocking, dir: &Path) -> villa::Result<Vec<u32>> {
    let rd = match eitri::fs::read_dir(b, dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut nums = Vec::new();
    for entry in rd {
        let name = entry?.file_name();
        let Some(n) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".seg"))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        nums.push(n);
    }
    nums.sort_unstable();
    Ok(nums)
}

/// Removes the segments in `dir` whose number `which` picks: how many.
fn remove_in(b: &saman::Blocking, dir: &Path, which: impl Fn(u32) -> bool) -> villa::Result<u32> {
    let at = eitri::open_path(b, dir, eitri::Kind::Dir)?;
    let mut removed = 0;
    for num in segments_in(b, dir)?.into_iter().filter(|n| which(*n)) {
        eitri::remove_beneath(
            b,
            std::os::fd::AsFd::as_fd(&at.fd),
            Path::new(&seg_name(num)),
        )?;
        removed += 1;
    }
    Ok(removed)
}

/// The records of a journal that knows the text of `s` only by its hash: the base, and a save point of it.
fn bare(s: &Settled, head: Option<Head>) -> Vec<Record> {
    vec![
        Record::Base {
            doc: s.doc,
            hash: s.hash,
            path: s.path.clone(),
            head: head.clone(),
            time_ms: now_ms(),
        },
        Record::Saving {
            doc: s.doc,
            upto: s.upto,
            hash: s.hash,
            seqs: s.seqs.clone(),
            head,
            time_ms: now_ms(),
        },
        Record::Saved {
            doc: s.doc,
            upto: s.upto,
            seqs: s.seqs.clone(),
        },
    ]
}

/// Raises each writer's next number in `into` to the larger of its own and `from`'s.
fn merge_seqs(into: &mut BTreeMap<WriterId, u64>, from: &[(WriterId, u64)]) {
    for (w, n) in from {
        let e = into.entry(*w).or_insert(0);
        *e = (*e).max(*n);
    }
}

/// The read of [`Journal::read_from`] and [`Journal::read_checked`]. A position that is not at a frame boundary of its
/// segment (past the file's end, or inside a frame: a power loss cut the file and the writer wrote on) is stale: that
/// segment is read from its start, and the reader's store drops the events it already has by their ids.
fn read_inner(
    b: &saman::Blocking,
    root: &Path,
    doc: DocId,
    from: JournalPos,
    tolerant: bool,
) -> villa::Result<Intake> {
    let dir = doc_dir(root, doc);
    let mut out = Intake {
        pos: from,
        ..Intake::default()
    };
    let nums: Vec<u32> = segments_in(b, &dir)?
        .into_iter()
        .filter(|n| *n >= from.segment)
        .collect();
    for (i, &num) in nums.iter().enumerate() {
        // asked before this segment is read: what the writer put into it is all there then
        let left = nums.get(i + 1).is_some_and(|next| {
            Segment::reader(b, &dir, &seg_name(*next), 0)
                .tolerant()
                .next()
                .is_some_and(|r| r.is_ok())
        });
        let start = if num == from.segment && has_boundary(b, &dir, &seg_name(num), from.offset)? {
            from.offset
        } else {
            0
        };
        let mut it = Segment::reader(b, &dir, &seg_name(num), start);
        if tolerant {
            it = it.tolerant();
        }
        let mut ended = left;
        for item in it.by_ref() {
            let (off, record) = item?;
            match record {
                Record::Event(ev) => {
                    out.events.push(ev);
                    out.at.push((num, off));
                }
                // one record: a reader gets its events, each with a place of its own inside the record
                Record::Step(step) => {
                    for (i, ev) in step.events().into_iter().enumerate() {
                        out.events.push(ev);
                        out.at.push((num, off + i as u64));
                    }
                }
                Record::Base { hash, path, .. } | Record::Whole(Whole { hash, path, .. }) => {
                    out.marks.push(Mark {
                        at: out.events.len(),
                        segment: num,
                        offset: off,
                        what: MarkWhat::Base { hash, path },
                    })
                }
                // with nothing unsaved the file's new text is what the next events stand on, as after a `Base`; else the
                // step is one more change of the unsaved text
                Record::Disk(d) if d.disk.clean => out.marks.push(Mark {
                    at: out.events.len(),
                    segment: num,
                    offset: off,
                    what: MarkWhat::Base {
                        hash: d.disk.file,
                        path: d.disk.path,
                    },
                }),
                Record::Disk(d) => {
                    for (i, ev) in d.disk.step.iter().flat_map(Step::events).enumerate() {
                        out.events.push(ev);
                        out.at.push((num, off + i as u64));
                    }
                }
                Record::Saving { upto, hash, .. } => out.marks.push(Mark {
                    at: out.events.len(),
                    segment: num,
                    offset: off,
                    what: MarkWhat::Saving {
                        upto,
                        hash,
                        done: false,
                    },
                }),
                // a `Saved` is for the last save before it
                Record::Saved { .. } => {
                    let last = out.marks.iter_mut().rev().find_map(|m| match &mut m.what {
                        MarkWhat::Saving { done, .. } => Some(done),
                        MarkWhat::Base { .. } => None,
                    });
                    if let Some(done) = last {
                        *done = true;
                    }
                }
                Record::End => ended = true,
                _ => {}
            }
        }
        out.bad.extend(
            it.take_bad()
                .into_iter()
                .map(|(offset, why, bytes)| BadRecord {
                    segment: num,
                    offset,
                    why: BadWhy::Undecodable { why, bytes },
                }),
        );
        if !ended {
            out.pos = JournalPos {
                segment: num,
                offset: it.next_offset(),
            };
            return Ok(out);
        }
        out.pos = JournalPos {
            segment: num + 1,
            offset: 0,
        };
    }
    Ok(out)
}

impl Journal {
    /// Opens the journal of `doc` under `root`: its last segment (a torn tail cut), or a first one. A crash can leave the
    /// segment before the last with no `End`; this writer ends it, so the hub's reader can move on.
    pub fn open(b2: &saman::Blocking, root: &Path, doc: DocId) -> villa::Result<Journal> {
        let dir = doc_dir(root, doc);
        eitri::fs::create_dir_all(b2, &dir)?;
        let lock = Arc::new(OnceLock::from(Held::take(b2, &dir)?));
        let nums = segments_in(b2, &dir)?;
        let num = nums.last().copied().unwrap_or(0);
        if let Some(before) = num.checked_sub(1).filter(|b| nums.contains(b)) {
            let seg = Segment::open(b2, &dir, &seg_name(before))?;
            if !seg.ends_with_end(b2)? {
                seg.append(&Record::End)?;
                seg.sync(b2)?;
            }
        }
        let seg = Segment::open(b2, &dir, &seg_name(num))?;
        Ok(Journal {
            dir,
            cur: Mutex::new(Cur::new(num, seg)),
            step: saman::Serial::new(),
            told: OnceLock::new(),
            later: None,
            _lock: lock,
        })
    }

    /// Looks at the folder of the journal of `doc` for [`Journal::open_later`]: none when someone writes it now.
    pub fn probe(b: &saman::Blocking, root: &Path, doc: DocId) -> villa::Result<Option<Probe>> {
        let dir = doc_dir(root, doc);
        let ours = saman::lock(&HELD).contains_key(&dir);
        if ours || Journal::held_elsewhere(b, root, doc)? {
            return Ok(None);
        }
        // a writer that ended in this process may have queued its last segment
        syncer::flush(b)?;
        let last = segments_in(b, &dir)?.last().copied();
        Ok(Some(Probe {
            next: last.map_or(0, |n| n + 1),
        }))
    }

    /// Opens the journal of `doc` with a new segment that begins with `begin`, and never waits: the syncer makes the folder,
    /// takes the lock, ends the segment before it and copies the text. When the folder is not as `probe` saw it, or
    /// another process writes it, or the disk refuses, the journal has failed ([`Journal::opened`]) and nothing in the
    /// folder has changed. `told` is as in [`Journal::on_trouble`].
    pub fn open_later(
        root: &Path,
        doc: DocId,
        probe: Probe,
        begin: Begin,
        told: Option<Told>,
    ) -> villa::Result<Journal> {
        let dir = doc_dir(root, doc);
        let lock: Arc<OnceLock<Held>> = Arc::default();
        let Begin {
            path,
            hash,
            text,
            head,
        } = begin;
        let mine = (dir.clone(), lock.clone(), path.clone(), head.clone());
        let first = move |b: &saman::Blocking| {
            let (dir, lock, path, head) = mine;
            eitri::fs::create_dir_all(b, &dir)?;
            let held = Held::take(b, &dir)?;
            let last = segments_in(b, &dir)?.last().copied();
            if last.map_or(0, |n| n + 1) != probe.next {
                return Err(villa::Error::conflict(format!(
                    "another process wrote the journal {}",
                    dir.display()
                )));
            }
            let text = text()?;
            if let Some(last) = last {
                Segment::end_left(b, &dir, &seg_name(last))?;
            }
            lock.get_or_init(|| held);
            Ok(vec![
                Record::Base {
                    doc,
                    hash,
                    path: path.clone(),
                    head,
                    time_ms: now_ms(),
                },
                Record::Text { doc, path, text },
            ])
        };
        let seg = Segment::start(&dir, &seg_name(probe.next), told.clone(), first)?;
        let mut cur = Cur::new(probe.next, seg);
        cur.path = path;
        cur.head = head;
        cur.typed = Some(0);
        Ok(Journal {
            dir,
            cur: Mutex::new(cur),
            step: saman::Serial::new(),
            told: told.map(OnceLock::from).unwrap_or_default(),
            later: Some(probe.next),
            _lock: lock,
        })
    }

    /// Whether the journal is open, or may still become so: a journal of [`Journal::open_later`] that the syncer could not
    /// open takes nothing, and only a new open helps.
    pub fn opened(&self) -> bool {
        let cur = saman::lock(&self.cur);
        let first = self.later == Some(cur.num) && cur.starts == 0;
        !(first && cur.seg.flushed() == 0 && cur.seg.trouble().is_some())
    }

    /// `head` is the git head that the next records are made at; none: no git.
    pub fn at_head(&self, head: Option<Head>) {
        saman::lock(&self.cur).head = head;
    }

    /// `told` runs when the journal's trouble begins or ends ([`Journal::trouble`]). The first one given counts.
    pub fn on_trouble(&self, told: Told) {
        let told = self.told.get_or_init(|| told).clone();
        saman::lock(&self.cur).seg.told(told);
    }

    /// Why what is typed now is not kept on the disk: a segment that failed, until the text that the journal started
    /// again with is there. None while the journal takes everything.
    pub fn trouble(&self) -> Option<Trouble> {
        let cur = saman::lock(&self.cur);
        let pending = || cur.was.clone().filter(|_| cur.seg.flushed() == 0);
        cur.seg.trouble().or_else(pending)
    }

    /// Whether the segment being written has failed: the next step needs [`Journal::start_again`] first.
    pub fn has_failed(&self) -> bool {
        saman::lock(&self.cur).seg.trouble().is_some()
    }

    /// How many times this writer started again.
    pub fn starts(&self) -> u32 {
        saman::lock(&self.cur).starts
    }

    /// Whether the journal keeps what it may of the saved text, and nothing was written since ([`Journal::settle`]).
    pub fn is_settled(&self) -> bool {
        saman::lock(&self.cur).settled
    }

    /// The journal goes on in its next segment with the whole text of the document, which has every event before it.
    /// A failed segment stays as it is. Never waits on the disk: the syncer makes the file and writes the text, and
    /// [`Journal::trouble`] says how that ended.
    pub fn start_again(&self, b: &saman::Blocking, with: Start) -> villa::Result<()> {
        let _turn = self.step.enter(b);
        let mut cur = saman::lock(&self.cur);
        let trouble = cur.seg.trouble();
        // a segment that has nothing whole takes the next try
        let empty = cur.seg.flushed() == 0 && (trouble.is_some() || cur.seg.next_offset() == 0);
        let num = if empty { cur.num } else { cur.num + 1 };
        if trouble.is_none() && !empty {
            cur.seg.append(&Record::End)?;
        }
        let Start {
            doc,
            path,
            file,
            upto,
            seqs,
            text,
            was,
        } = with;
        cur.path.clone_from(&path);
        cur.last = upto;
        cur.owed = None;
        let head = cur.head.clone();
        let first = move |_: &saman::Blocking| {
            let text = text()?;
            Ok(vec![Record::Whole(Whole {
                doc,
                path,
                file,
                upto,
                seqs,
                hash: content_hash(&text),
                text,
                head,
                time_ms: now_ms(),
            })])
        };
        cur.seg = Segment::start(&self.dir, &seg_name(num), self.told.get().cloned(), first)?;
        cur.num = num;
        cur.typed = Some(0);
        cur.saves = 0;
        cur.starts += 1;
        cur.was = trouble.or(was);
        cur.settled = false;
        Ok(())
    }

    /// What a step on the segment being written gave: a step that fails leaves a hole, so the segment has failed.
    fn whole_or_failed<R>(&self, did: villa::Result<R>) -> villa::Result<R> {
        if let Err(e) = &did {
            // off the lock: who is told may ask the journal
            let seg = saman::lock(&self.cur).seg.clone();
            seg.fail(e);
        }
        did
    }

    /// Ends the segment being written and starts the next one. The next segment is opened first (an open writes no frame);
    /// then the `End` is queued and the switch is made in one short step under the data lock, so [`Journal::pos`] never
    /// shows an ended segment as current. The syncer is one FIFO, so no frame of the next segment is on disk before the
    /// `End`, and nothing waits on the disk. The caller holds a turn of `step`: no second rotation starts meanwhile.
    fn rotate(&self, b: &saman::Blocking) -> villa::Result<()> {
        let num = {
            let cur = saman::lock(&self.cur);
            if let Some(why) = cur.seg.trouble() {
                return Err(villa::Error::io(format!(
                    "the log cannot be written: {why}"
                )));
            }
            cur.num + 1
        };
        // the syncer makes the folder of a journal that it opens
        let made = saman::lock(&self.cur).seg.clone();
        if !made.has_file() {
            made.sync(b)?;
        }
        let next = Segment::open(b, &self.dir, &seg_name(num))?;
        if let Some(told) = self.told.get() {
            next.told(told.clone());
        }
        let mut cur = saman::lock(&self.cur);
        cur.seg.append(&Record::End)?;
        cur.seg = next;
        cur.num = num;
        cur.was = None;
        Ok(())
    }

    /// The next segment, when the one being written is full. In the caller's turn of `step`.
    fn room(&self, b: &saman::Blocking) -> villa::Result<()> {
        let full = saman::lock(&self.cur).seg.next_offset() >= SEGMENT_BYTES;
        if full {
            self.rotate(b)?;
        }
        Ok(())
    }

    fn put(&self, b: &saman::Blocking, r: &Record) -> villa::Result<()> {
        let _turn = self.step.enter(b);
        self.queue(b, r)
    }

    /// Queues a record that changes the text, in the caller's turn of `step`. The text that it stands on goes first, when
    /// the journal has it not.
    fn queue(&self, b: &saman::Blocking, r: &Record) -> villa::Result<()> {
        self.whole_or_failed(self.room(b))?;
        let mut cur = saman::lock(&self.cur);
        if let Some(owed) = cur.owed.take() {
            cur.text(owed.doc, owed.text)?;
        }
        cur.seg.append(r)?;
        cur.settled = false;
        let bytes =
            |edits: &[StepEdit]| -> usize { edits.iter().map(|e| e.del.len() + e.ins.len()).sum() };
        let (typed, last) = match r {
            Record::Event(ev) | Record::Applied(ev) => match &ev.op {
                Op::Insert { text, .. } | Op::Delete { text, .. } => (text.len(), Some(ev.id)),
                _ => (0, Some(ev.id)),
            },
            Record::Step(s) => (bytes(&s.edits), Some(s.last())),
            Record::Disk(d) => (bytes(&d.disk.edits), d.disk.step.as_ref().map(Step::last)),
            _ => (0, None),
        };
        cur.typed = cur.typed.map(|n| n.saturating_add(typed));
        cur.last = last.or(cur.last);
        Ok(())
    }

    pub fn append(&self, b: &saman::Blocking, ev: &Event) -> villa::Result<()> {
        self.put(b, &Record::Event(ev.clone()))
    }

    /// Queues `step`, one record. Never waits on the disk.
    pub fn append_step(&self, b: &saman::Blocking, step: &Step) -> villa::Result<()> {
        self.put(b, &Record::Step(step.clone()))
    }

    /// Queues `ev`, an event from the bus that the document applied: kept for a replay, skipped by the hub's reader.
    pub fn append_applied(&self, b: &saman::Blocking, ev: &Event) -> villa::Result<()> {
        self.put(b, &Record::Applied(ev.clone()))
    }

    /// Queues `d`: the document took another text of the file, `text`. Never waits on the disk. A journal that keeps nothing
    /// of its file's text ([`Keep::Nothing`]) says only the hash of it.
    pub fn append_disk(&self, b: &saman::Blocking, d: Disk, text: TextOf) -> villa::Result<()> {
        self.append_disk_at_work(b, DiskRecord { disk: d, git: None }, text)
    }

    /// [`Journal::append_disk`] for a text that git may have written before it said its branch.
    pub fn append_disk_at_work(
        &self,
        b: &saman::Blocking,
        record: DiskRecord,
        text: TextOf,
    ) -> villa::Result<()> {
        let _turn = self.step.enter(b);
        saman::lock(&self.cur).head.clone_from(&record.disk.head);
        let bare = saman::lock(&self.cur).owed.is_some();
        if !(bare && record.disk.clean) {
            return self.queue(b, &Record::Disk(Box::new(record)));
        }
        let d = record.disk;
        self.put_base(b, d.doc, d.file, d.path.as_deref())?;
        let mut cur = saman::lock(&self.cur);
        cur.last = d.step.as_ref().map(Step::last).or(cur.last);
        cur.owed = Some(Owed {
            doc: d.doc,
            hash: d.file,
            text,
        });
        Ok(())
    }

    /// Writes the intent of a save: the file is about to hold the text up to `upto`, whose bytes have the hash `hash`; `seqs`
    /// are each writer's next number. Queued like any record; the segment it returns is what the save job syncs before it
    /// replaces the file, so the intent is on disk first and the editing path never waits.
    pub fn saving(
        &self,
        doc: DocId,
        upto: Option<EventId>,
        hash: [u8; 32],
        seqs: Vec<(WriterId, u64)>,
    ) -> villa::Result<Segment> {
        let mut cur = saman::lock(&self.cur);
        cur.settled = false;
        cur.seg.append(&Record::Saving {
            doc,
            upto,
            hash,
            seqs,
            head: cur.head.clone(),
            time_ms: now_ms(),
        })?;
        Ok(cur.seg.clone())
    }

    /// Writes what the events that follow stand on: a text of `doc` with the hash `hash`, which does not hold the unsaved
    /// events before this record. `path` is the document's file. Never waits on the disk.
    pub fn base(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        hash: [u8; 32],
        path: Option<&Path>,
    ) -> villa::Result<()> {
        let _turn = self.step.enter(b);
        self.put_base(b, doc, hash, path)
    }

    /// The `Base` record, in the caller's turn of `step`.
    fn put_base(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        hash: [u8; 32],
        path: Option<&Path>,
    ) -> villa::Result<()> {
        let path = path.map(Path::to_path_buf);
        self.whole_or_failed(self.room(b))?;
        let mut cur = saman::lock(&self.cur);
        cur.path.clone_from(&path);
        cur.typed = None;
        cur.owed = None;
        cur.settled = false;
        let head = cur.head.clone();
        cur.seg.append(&Record::Base {
            doc,
            hash,
            path,
            head,
            time_ms: now_ms(),
        })?;
        Ok(())
    }

    /// [`Journal::base`] with the text itself, `text` (the bytes with the hash `hash`): a restart needs no file to show
    /// what the events after it made. The syncer copies it.
    pub fn base_text(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        hash: [u8; 32],
        path: Option<&Path>,
        text: TextOf,
    ) -> villa::Result<()> {
        let _turn = self.step.enter(b);
        self.put_base(b, doc, hash, path)?;
        saman::lock(&self.cur).text(doc, text)
    }

    /// The save point of a text that is the file's again with no save (every change was taken back): the text up to
    /// `upto` has the hash `hash`, which is the file's. No save may run. Never waits on the disk.
    pub fn settled(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        upto: Option<EventId>,
        hash: [u8; 32],
        seqs: Vec<(WriterId, u64)>,
    ) -> villa::Result<()> {
        let _turn = self.step.enter(b);
        self.saving(doc, upto, hash, seqs.clone())?;
        self.save_point(b, doc, upto, seqs)
    }

    /// Writes the save point of `doc`: its file holds the text up to the event `upto` (the last event of the journal when
    /// the save took the text; events appended since come after the record and stay unsaved). `seqs` are each writer's next
    /// number. Starts the next segment, so the segments before it can be retired once the hub has taken them. Never waits
    /// on the disk.
    pub fn mark_saved(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        upto: Option<EventId>,
        seqs: Vec<(WriterId, u64)>,
    ) -> villa::Result<()> {
        let _turn = self.step.enter(b);
        self.save_point(b, doc, upto, seqs)
    }

    /// The save point and the next segment, in the caller's turn of `step`.
    fn save_point(
        &self,
        b: &saman::Blocking,
        doc: DocId,
        upto: Option<EventId>,
        seqs: Vec<(WriterId, u64)>,
    ) -> villa::Result<()> {
        {
            let mut cur = saman::lock(&self.cur);
            cur.settled = false;
            cur.seg.append(&Record::Saved { doc, upto, seqs })?;
        }
        self.whole_or_failed(self.rotate(b))
    }

    /// The save that began when the journal had started `starts` times ([`Journal::starts`]) reached the file, which has
    /// the text with the hash `hash` now: its save point. `said`: its intent is in the journal ([`Journal::saving`]). A
    /// journal that started again meanwhile has a later text, so it gets the save whole and keeps that text. What stays of
    /// the saved text is for [`Journal::settle`].
    pub fn save_reached(
        &self,
        b: &saman::Blocking,
        (doc, upto, hash): (DocId, Option<EventId>, [u8; 32]),
        seqs: Vec<(WriterId, u64)>,
        (starts, said): (u32, bool),
    ) -> villa::Result<()> {
        let _turn = self.step.enter(b);
        if self.starts() != starts || !said {
            self.saving(doc, upto, hash, seqs.clone())?;
        }
        self.save_point(b, doc, upto, seqs)
    }

    /// The file has all of the document's text (`s`): the journal keeps of it what `keep` says, and drops what nobody
    /// needs any more, for a normal file only what the hub has `taken`. False when nothing was done: `keep` is not known,
    /// or an edit came since. It waits on the disk.
    pub fn settle(
        &self,
        b: &saman::Blocking,
        s: Settled,
        keep: Keep,
        taken: JournalPos,
    ) -> villa::Result<bool> {
        if keep == Keep::NotKnown {
            return Ok(false);
        }
        let done = {
            let cur = saman::lock(&self.cur);
            // a journal that kept the text of a normal file still has it: a file that is private now keeps nothing
            cur.settled && (keep == Keep::Text || cur.owed.is_some())
        };
        if done {
            return Ok(true);
        }
        let history = crate::history::of_journals(self.root());
        if keep == Keep::Nothing {
            if let (Some(history), Some(path)) = (&history, &s.path) {
                // the editor deletes it too when the hub says the word, and tells the user there if it stays
                history.forget_file(b, path);
            }
            return self.forget(b, s, Aside::Stays);
        }
        // before the next key can end this call: what the history must not keep of this save
        if let (Some(history), Some(path), true) = (&history, &s.path, s.saved) {
            history.saved(path);
        }
        let mut s = s;
        let mut secret = false;
        {
            let _turn = self.step.enter(b);
            if !s.saved || self.went_on(&s) {
                return Ok(false);
            }
            if history.is_some() {
                let text = (s.text)()?;
                secret = stig::secret::content(&text);
                s.text = Box::new(move || Ok(text));
            }
            self.worth_its_bytes(s)?;
        }
        self.retire_as(b, taken, secret)?;
        Ok(true)
    }

    fn root(&self) -> &Path {
        self.dir.parent().unwrap_or(&self.dir)
    }

    /// Whether the journal got another event since `s` was taken.
    fn went_on(&self, s: &Settled) -> bool {
        let last = saman::lock(&self.cur).last;
        last.is_some() && last != s.upto
    }

    /// The `Text` record of a saved text, when it is small, as much was typed since the last one, or many saves had none.
    /// In the caller's turn.
    fn worth_its_bytes(&self, s: Settled) -> villa::Result<()> {
        let mut cur = saman::lock(&self.cur);
        cur.saves += 1;
        let worth = s.len <= TEXT_ALWAYS
            || cur.typed.is_none_or(|n| n >= s.len)
            || cur.saves >= SAVES_WITH_NO_TEXT;
        if worth {
            cur.text(s.doc, s.text)?;
        }
        cur.settled = true;
        Ok(())
    }

    /// The journal holds none of the document's text any more: a new segment that only names the file and its hash is on
    /// the disk first, and then the others go, so a crash between leaves more text and never less. False when an edit came
    /// since, or when some text of the user was set aside and `aside` keeps it: it is nowhere else. The turn is held only to
    /// queue the records, so no key press waits for the disk.
    fn forget(&self, b: &saman::Blocking, s: Settled, aside: Aside) -> villa::Result<bool> {
        self.sync(b)?;
        if self.keeps_aside(b, aside)? {
            return Ok(false);
        }
        let (seg, num) = {
            let _turn = self.step.enter(b);
            if self.went_on(&s) {
                return Ok(false);
            }
            let mut cur = saman::lock(&self.cur);
            if cur.owed.as_ref().is_none_or(|o| o.hash != s.hash) {
                self.start_bare(&mut cur, s)?;
            }
            (cur.seg.clone(), cur.num)
        };
        seg.sync(b)?;
        eitri::sync::dir(b, &self.dir)?;
        remove_in(b, &self.dir, |n| n < num)?;
        let mut cur = saman::lock(&self.cur);
        // still so when nothing was written while the older segments went
        cur.settled = cur.num == num && cur.owed.is_some();
        Ok(true)
    }

    /// The next segment, which says the hash of the text of `s` and not the text. Never waits.
    fn start_bare(&self, cur: &mut Cur, s: Settled) -> villa::Result<()> {
        let bare = bare(&s, cur.head.clone());
        if !s.saved {
            // the steps that took each other back get their save point, or the new base would set them aside
            for r in &bare[1..] {
                cur.seg.append(r)?;
            }
        }
        cur.seg.append(&Record::End)?;
        let num = cur.num + 1;
        let told = self.told.get().cloned();
        cur.seg = Segment::start(&self.dir, &seg_name(num), told, move |_| Ok(bare))?;
        cur.num = num;
        cur.was = None;
        cur.typed = None;
        cur.path = s.path;
        cur.owed = Some(Owed {
            doc: s.doc,
            hash: s.hash,
            text: s.text,
        });
        Ok(())
    }

    /// [`Journal::settle`] with [`Keep::Nothing`] for the journal of `doc` that nobody has open: a crash can leave one with
    /// the text of a file that has it all. `file_has` is as in [`Journal::read_unsaved`]; `nothing` says of what the journal
    /// has whether the file has it all. False when it does not, or when someone has the journal open.
    pub fn forget_left(
        b: &saman::Blocking,
        root: &Path,
        doc: DocId,
        file_has: &dyn Fn(&[u8; 32]) -> villa::Result<bool>,
        nothing: &dyn Fn(&Unsaved) -> bool,
    ) -> villa::Result<bool> {
        Journal::left_bare(b, (root, doc), file_has, nothing, None)
    }

    /// [`Journal::hand_over`] for the journal of `doc` that nobody has open, as [`Journal::forget_left`]: the history
    /// takes the saved changes first.
    pub fn hand_over_left(
        b: &saman::Blocking,
        of: (&Path, DocId),
        file_has: &dyn Fn(&[u8; 32]) -> villa::Result<bool>,
        nothing: &dyn Fn(&Unsaved) -> bool,
        aside: Aside,
    ) -> villa::Result<bool> {
        Journal::left_bare(b, of, file_has, nothing, Some(aside))
    }

    /// `give`: the history takes the saved changes first.
    fn left_bare(
        b: &saman::Blocking,
        (root, doc): (&Path, DocId),
        file_has: &dyn Fn(&[u8; 32]) -> villa::Result<bool>,
        nothing: &dyn Fn(&Unsaved) -> bool,
        give: Option<Aside>,
    ) -> villa::Result<bool> {
        let dir = doc_dir(root, doc);
        // what a writer of this process queued before it ended is on the disk, and none opens the journal meanwhile. The
        // syncer takes that turn too, so nothing here waits for it
        let takes = TAKES.load(Ordering::Acquire);
        syncer::flush(b)?;
        let _turn = TAKING.enter(b);
        if TAKES.load(Ordering::Acquire) != takes || saman::lock(&HELD).contains_key(&dir) {
            return Ok(false);
        }
        let file = eitri::open_lock(b, &dir.join("lock"), 0o600)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        let mut found = Journal::read_unsaved(b, root, doc, file_has)?;
        if give == Some(Aside::Goes) {
            found.aside.clear();
        }
        let last = segments_in(b, &dir)?.last().copied();
        let (Some(hash), Some(last)) = (found.base, last) else {
            return Ok(false);
        };
        if !nothing(&found)
            || give.is_some() && !handed_over(b, &dir, found.path.clone(), |_| true)?
        {
            return Ok(false);
        }
        let s = Settled {
            doc,
            path: found.path,
            upto: found.events.last().map(|e| e.id),
            seqs: found.seqs.into_iter().collect(),
            saved: false,
            hash,
            len: 0,
            text: Box::new(|| Ok(Vec::new())),
        };
        let bare = bare(&s, found.head);
        Segment::add_left(
            b,
            &dir,
            &seg_name(last),
            &[&bare[1..], &[Record::End]].concat(),
        )?;
        Segment::add_left(b, &dir, &seg_name(last + 1), &bare)?;
        eitri::sync::dir(b, &dir)?;
        remove_in(b, &dir, |n| n <= last)?;
        Ok(true)
    }

    /// The events of `doc` that the file does not hold, in order. At a save point, the events up to its `upto` are
    /// dropped (an `upto` not among the events read was dropped by an earlier point or retired: nothing more goes); a
    /// journal with no save point gives all of its events. At a `Base` record the events before it are set aside
    /// ([`Unsaved::aside`]): no save point drops them.
    ///
    /// A `Saving` record with no `Saved` after it is a save that may have reached the file: `file_has` is asked whether the
    /// file's content hash is the record's; if so the save counts. The result also gives each writer's next event number.
    pub fn read_unsaved(
        b: &saman::Blocking,
        root: &Path,
        doc: DocId,
        file_has: &dyn Fn(&[u8; 32]) -> villa::Result<bool>,
    ) -> villa::Result<Unsaved> {
        let mut fold = Fold::read(b, &doc_dir(root, doc))?;
        if let Some((upto, hash)) = fold.pending
            && file_has(&hash)?
        {
            fold.saved(upto);
            fold.out.resolved = Some(upto);
        }
        fold.out.events = fold.events.into_iter().map(|(_, ev)| ev).collect();
        Ok(fold.out)
    }

    /// The documents that have a journal under `root`, in id order.
    pub fn documents(b: &saman::Blocking, root: &Path) -> villa::Result<Vec<DocId>> {
        let rd = match eitri::fs::read_dir(b, root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for entry in rd {
            let name = entry?.file_name();
            let id = name
                .to_str()
                .filter(|s| s.len() == 16)
                .and_then(|s| u64::from_str_radix(s, 16).ok());
            out.extend(id.map(DocId));
        }
        out.sort_unstable();
        Ok(out)
    }

    /// Whether another process writes the journal of `doc` now.
    pub fn held_elsewhere(b: &saman::Blocking, root: &Path, doc: DocId) -> villa::Result<bool> {
        let dir = doc_dir(root, doc);
        let lock = dir.join("lock");
        // the look takes the lock for a moment: no open of this process may meet it
        let _turn = TAKING.enter(b);
        if saman::lock(&HELD).contains_key(&dir) || !eitri::fs::is_file(b, &lock) {
            return Ok(false);
        }
        match eitri::open_lock(b, &lock, 0o600)?.try_lock() {
            Ok(()) => Ok(false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Each writer's next event number over every journal under `root` (all documents): the larger of any saved record's
    /// numbers and one more than any event's number. A new document set starts its counters at or above it (spec 4.7.1).
    /// A journal that cannot be read to its end counts as far as it can be read: it keeps no other document from its own.
    pub fn next_seqs(b: &saman::Blocking, root: &Path) -> villa::Result<BTreeMap<WriterId, u64>> {
        let mut next = BTreeMap::new();
        for doc in Journal::documents(b, root)? {
            let dir = doc_dir(root, doc);
            for num in segments_in(b, &dir).unwrap_or_default() {
                for (_, record) in Segment::reader(b, &dir, &seg_name(num), 0)
                    .tolerant()
                    .map_while(Result::ok)
                {
                    match record {
                        Record::Event(ev) | Record::Applied(ev) => {
                            merge_seqs(&mut next, &[(ev.id.writer, ev.id.seq + 1)]);
                        }
                        Record::Saving { seqs, .. } | Record::Saved { seqs, .. } => {
                            merge_seqs(&mut next, &seqs);
                        }
                        Record::Step(s) => {
                            merge_seqs(&mut next, &[(s.first.writer, s.last().seq + 1)]);
                        }
                        Record::Whole(w) => merge_seqs(&mut next, &w.seqs),
                        Record::Disk(d) => {
                            let last = d.disk.step.as_ref().map(Step::last);
                            merge_seqs(&mut next, last.map(|l| (l.writer, l.seq + 1)).as_slice());
                        }
                        Record::Base { .. }
                        | Record::Snapshot(_)
                        | Record::Seal(_)
                        | Record::Text { .. }
                        | Record::End => {}
                    }
                }
            }
        }
        Ok(next)
    }

    /// Whether the journal holds typing that no save wrote before the record at `segment` and `offset`: what a `Base` there
    /// sets aside. A record that is no record is passed over.
    pub fn unsaved_before(
        b: &saman::Blocking,
        root: &Path,
        doc: DocId,
        segment: u32,
        offset: u64,
    ) -> villa::Result<bool> {
        let dir = doc_dir(root, doc);
        let mut f = Fold::default();
        'read: for num in segments_in(b, &dir)? {
            for item in Segment::reader(b, &dir, &seg_name(num), 0).tolerant() {
                let (at, record) = item?;
                if (num, at) >= (segment, offset) {
                    break 'read;
                }
                f.step(num, record);
            }
        }
        let typed = f
            .events
            .iter()
            .map(|(_, e)| e)
            .chain(&f.out.aside)
            .any(|e| matches!(e.op, Op::Insert { .. } | Op::Delete { .. }));
        Ok(typed || f.out.over.is_some())
    }

    /// The folder of the journal of `doc`: how a user finds one that cannot be read.
    pub fn folder(root: &Path, doc: DocId) -> PathBuf {
        doc_dir(root, doc)
    }

    /// The file of the journal of `doc`, by the first record that names it: a journal is of one file for its whole life.
    /// None when no record that can be read names one. It reads no more than up to that record.
    pub fn file_of(b: &saman::Blocking, root: &Path, doc: DocId) -> Option<PathBuf> {
        let dir = doc_dir(root, doc);
        let nums = segments_in(b, &dir).unwrap_or_default();
        nums.into_iter().find_map(|num| {
            Segment::reader(b, &dir, &seg_name(num), 0)
                .tolerant()
                .map_while(Result::ok)
                .find_map(|(_, record)| path_in(&record))
        })
    }

    /// Moves the journal of `doc`, which cannot be read, out of the way of a new one and gives its new folder, beside the
    /// other journals. Nothing removes it. `Conflict` while someone writes it.
    pub fn set_aside(b: &saman::Blocking, root: &Path, doc: DocId) -> villa::Result<PathBuf> {
        let dir = doc_dir(root, doc);
        let used = || villa::Error::conflict(format!("the journal {} is in use", dir.display()));
        let _turn = TAKING.enter(b);
        if saman::lock(&HELD).contains_key(&dir) {
            return Err(used());
        }
        let lock = eitri::open_lock(b, &dir.join("lock"), 0o600)?;
        if lock.try_lock().is_err() {
            return Err(used());
        }
        let name = |n: u32| root.join(format!("{:016x}{DAMAGED}{n}", doc.0));
        let to = (1..)
            .map(name)
            .find(|p| !eitri::fs::present(b, p))
            .unwrap_or_else(|| name(0));
        eitri::fs::rename(b, &dir, &to)?;
        Ok(to)
    }

    /// [`Journal::read_from`] for a reader that must not stop at a bad record: a frame that is whole but is no record is
    /// skipped and given in `bad`, with its place, and the reader goes on after it (the position moves past it).
    pub fn read_checked(
        b: &saman::Blocking,
        root: &Path,
        doc: DocId,
        from: JournalPos,
    ) -> villa::Result<Intake> {
        read_inner(b, root, doc, from, true)
    }

    /// Waits until everything appended so far is on disk (shutdown; a save).
    pub fn sync(&self, b: &saman::Blocking) -> villa::Result<()> {
        let seg = saman::lock(&self.cur).seg.clone();
        seg.sync(b)
    }

    /// Where the next event goes: the writer's position.
    pub fn pos(&self) -> JournalPos {
        let cur = saman::lock(&self.cur);
        JournalPos {
            segment: cur.num,
            offset: cur.seg.next_offset(),
        }
    }

    /// The events on disk from `from`, and the position after the last one: a reader's call (the hub's). A segment is
    /// complete only at its `End` record; one with none is the live tail, and the position stays in it, after the last whole
    /// record (a torn tail that the writer has not finished is not an event yet). `Applied` records are not the hub's.
    pub fn read_from(
        b: &saman::Blocking,
        root: &Path,
        doc: DocId,
        from: JournalPos,
    ) -> villa::Result<(Vec<Event>, JournalPos)> {
        let got = read_inner(b, root, doc, from, false)?;
        Ok((got.events, got.pos))
    }

    /// The saves of `doc` that the journal still holds, the oldest first: when each was, and the hash of the bytes that it
    /// wrote. A save writes its record before it replaces the file, so a file that a save changed has it here.
    pub fn saves(
        b: &saman::Blocking,
        root: &Path,
        doc: DocId,
    ) -> villa::Result<Vec<(u64, [u8; 32])>> {
        let dir = doc_dir(root, doc);
        let mut saves = Vec::new();
        for num in segments_in(b, &dir)? {
            for item in Segment::reader(b, &dir, &seg_name(num), 0).tolerant() {
                if let Record::Saving { time_ms, hash, .. } = item?.1 {
                    saves.push((time_ms, hash));
                }
            }
        }
        Ok(saves)
    }

    /// Removes the whole segments the hub has taken (before `taken.segment`) and that the file no longer needs: those
    /// before the segment of the newest save point's `upto` event. With no save point nothing goes. The segment being
    /// written is never removed. Returns how many were removed. The editor is the journal's one remover.
    ///
    /// With a history owner for these journals ([`crate::history`]), a segment goes only when the owner says that its
    /// records are on the disk.
    pub fn retire(&self, b: &saman::Blocking, taken: JournalPos) -> villa::Result<u32> {
        self.retire_as(b, taken, false)
    }

    /// `secret`: the saved text holds a secret, so the history takes nothing of it.
    fn retire_as(
        &self,
        b: &saman::Blocking,
        taken: JournalPos,
        secret: bool,
    ) -> villa::Result<u32> {
        // the records are read from the files: what is queued must be on disk first, or the newest save point is missed
        self.sync(b)?;
        let current = saman::lock(&self.cur).num;
        let nums = segments_in(b, &self.dir)?;
        // the newest save point: the last `Saved` of the newest segment that has one
        let mut saved: Option<(u32, Option<EventId>)> = None;
        for &num in nums.iter().rev() {
            let mut last = None;
            for item in Segment::reader(b, &self.dir, &seg_name(num), 0) {
                if let Record::Saved { upto, .. } = item?.1 {
                    last = Some(upto);
                }
            }
            if let Some(upto) = last {
                saved = Some((num, upto));
                break;
            }
        }
        let Some((saved_seg, upto)) = saved else {
            return Ok(0);
        };
        // keep the segment of the event the file has: its later events are unsaved, and an earlier one holds nothing needed
        let mut floor = saved_seg;
        // and all from the first event that was set aside (its text is nowhere else on this machine), from the text that the
        // unsaved events stand on, and from the name of the file
        let fold = Fold::read(b, &self.dir)?;
        let needed = [fold.aside_from, fold.text_from, fold.path_from]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(u32::MAX);
        if let Some(id) = upto {
            'found: for &num in nums.iter().rev().filter(|n| **n <= saved_seg) {
                for item in Segment::reader(b, &self.dir, &seg_name(num), 0) {
                    let in_step = |s: &Step| {
                        s.first.writer == id.writer
                            && (s.first.seq..=s.last().seq).contains(&id.seq)
                    };
                    let here = match item?.1 {
                        Record::Event(ev) | Record::Applied(ev) => ev.id == id,
                        Record::Step(s) => in_step(&s),
                        Record::Disk(d) => d.disk.step.as_ref().is_some_and(in_step),
                        _ => false,
                    };
                    if here {
                        floor = num;
                        break 'found;
                    }
                }
            }
        }
        let goes = |num| num < taken.segment && num < floor.min(needed) && num < current;
        if let Some(history) = crate::history::of_journals(self.root())
            && !give(b, &self.dir, &history, fold.out.path.clone(), &goes, secret)?
        {
            return Ok(0);
        }
        remove_in(b, &self.dir, goes)
    }

    /// The user deletes a text everywhere, and the file has all of the document's text: the history takes the saved
    /// changes, and then the journal holds none of the document's text, as for a private file. False when an edit came
    /// since `s`, when text of the user was set aside and `aside` keeps it, or when the history did not take the changes.
    pub fn hand_over(&self, b: &saman::Blocking, s: Settled, aside: Aside) -> villa::Result<bool> {
        self.sync(b)?;
        Ok(handed_over(b, &self.dir, s.path.clone(), |_| true)? && self.forget(b, s, aside)?)
    }

    /// [`Journal::hand_over`] for a document with unsaved text, after [`Journal::start_again`]: only the segments
    /// before the text that the journal started again with go.
    pub fn hand_over_older(&self, b: &saman::Blocking, aside: Aside) -> villa::Result<bool> {
        self.sync(b)?;
        let (num, path) = {
            let cur = saman::lock(&self.cur);
            (cur.num, cur.path.clone())
        };
        let older = |n| n < num;
        if self.keeps_aside(b, aside)? || !handed_over(b, &self.dir, path, older)? {
            return Ok(false);
        }
        remove_in(b, &self.dir, older)?;
        Ok(true)
    }

    /// Whether text of the user was set aside, and `aside` keeps it.
    fn keeps_aside(&self, b: &saman::Blocking, aside: Aside) -> villa::Result<bool> {
        Ok(aside == Aside::Stays && !Fold::read(b, &self.dir)?.out.aside.is_empty())
    }

    /// Removes the damaged journal in `folder`, one that [`Journal::set_aside`] moved out of the way. Only the user asks
    /// for it. Another folder is refused.
    pub fn remove_damaged(b: &saman::Blocking, root: &Path, folder: &Path) -> villa::Result<()> {
        if !damaged(b, root).iter().any(|f| f == folder) {
            return Err(villa::Error::invalid(format!(
                "{} is no damaged journal",
                folder.display()
            )));
        }
        eitri::fs::remove_dir_all(b, folder)?;
        eitri::sync::dir(b, root)?;
        Ok(())
    }
}

/// The history that takes from the journals beside `dir`, when there is one, has the saved changes of the segments that
/// `goes` picks. False when it did not take them.
fn handed_over(
    b: &saman::Blocking,
    dir: &Path,
    path: Option<PathBuf>,
    goes: impl Fn(u32) -> bool,
) -> villa::Result<bool> {
    match crate::history::of_journals(dir.parent().unwrap_or(dir)) {
        Some(history) => give(b, dir, &history, path, &goes, false),
        None => Ok(true),
    }
}

/// Gives `history` the committed entries of the segments in `dir` that `goes` picks, as those of the file `path`. False
/// when they are not on the disk there.
fn give(
    b: &saman::Blocking,
    dir: &Path,
    history: &crate::history::History,
    path: Option<PathBuf>,
    goes: &impl Fn(u32) -> bool,
    secret: bool,
) -> villa::Result<bool> {
    let mut committed = crate::history::Committed::default();
    let mut some = false;
    for num in segments_in(b, dir)? {
        // those that stay too: the save of a step can be there
        for item in Segment::reader(b, dir, &seg_name(num), 0) {
            some |= goes(num);
            committed.take(item?.1, goes(num));
        }
    }
    if !some {
        return Ok(true);
    }
    let doc = dir.file_name().unwrap_or_default();
    Ok(history.take(
        b,
        crate::history::Take {
            doc: doc.to_string_lossy().into_owned(),
            path,
            entries: committed.done(),
            secret,
        },
    ))
}

/// The records of the journal of `doc` under `root`, in order, of the segments that `which` picks.
pub(crate) fn records_of(
    b: &saman::Blocking,
    root: &Path,
    doc: DocId,
    which: impl Fn(u32) -> bool,
) -> villa::Result<Vec<Record>> {
    let dir = doc_dir(root, doc);
    let mut records = Vec::new();
    for num in segments_in(b, &dir)?.into_iter().filter(|n| which(*n)) {
        for item in Segment::reader(b, &dir, &seg_name(num), 0).tolerant() {
            records.push(item?.1);
        }
    }
    Ok(records)
}

/// The folders under `root` of the journals that were moved out of the way ([`Journal::set_aside`]).
pub(crate) fn damaged(b: &saman::Blocking, root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = eitri::fs::read_dir(b, root)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.to_string_lossy().contains(DAMAGED))
        .collect();
    out.sort();
    out
}

/// The file that a record of a journal names.
pub(crate) fn path_in(record: &Record) -> Option<PathBuf> {
    match record {
        Record::Base { path, .. } | Record::Text { path, .. } => path.clone(),
        Record::Whole(w) => w.path.clone(),
        Record::Disk(d) => d.disk.path.clone(),
        _ => None,
    }
}

/// What is left of the journal in `dir`, which cannot be read to its end: its records as far as they can be read, and all
/// of its bytes.
pub(crate) fn left_of(b: &saman::Blocking, dir: &Path) -> (Vec<Record>, Vec<u8>) {
    let (mut records, mut bytes) = (Vec::new(), Vec::new());
    for num in segments_in(b, dir).unwrap_or_default() {
        bytes.extend(eitri::fs::read(b, dir.join(seg_name(num))).unwrap_or_default());
        records.extend(
            Segment::reader(b, dir, &seg_name(num), 0)
                .tolerant()
                .map_while(Result::ok)
                .map(|(_, record)| record),
        );
    }
    (records, bytes)
}

/// What a checked read of a journal found: the events, the position after the last record read, and the records it skipped.
#[derive(Debug, Default)]
pub struct Intake {
    pub events: Vec<Event>,
    /// Where each event of `events` is: its segment and the offset of its record.
    pub at: Vec<(u32, u64)>,
    pub pos: JournalPos,
    pub bad: Vec<BadRecord>,
    /// The records between the events that say what text they stand on: each `Base` and `Saving`, in journal order.
    pub marks: Vec<Mark>,
}

/// A record of a journal that says what text the events stand on, with its place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// How many events of the read come before it.
    pub at: usize,
    pub segment: u32,
    pub offset: u64,
    pub what: MarkWhat,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkWhat {
    /// The events after it stand on a text with `hash`; `path` is its file.
    Base {
        hash: [u8; 32],
        path: Option<PathBuf>,
    },
    /// A save of the text up to the event `upto`, with `hash`. `done`: its `Saved` record is in the read too, so the
    /// file got that text.
    Saving {
        upto: Option<EventId>,
        hash: [u8; 32],
        done: bool,
    },
}

/// A record of a journal that is whole (its frame is sound) but is no record: where it is and why it was skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadRecord {
    pub segment: u32,
    pub offset: u64,
    pub why: BadWhy,
}

/// Why a record was skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BadWhy {
    /// The record is no record that the hub can take: the payload does not decode (an unknown kind or format, or damaged
    /// fields), or a number in it cannot be kept. `why` is the detail; `bytes` is the payload as the journal has it, so
    /// no typed text leaves the hub with the record. Empty in a row that an older version wrote.
    Undecodable { why: String, bytes: Vec<u8> },
    /// An event whose parent the stream did not get within the hub's wait: the missing parent, and the whole event, which
    /// is nowhere else in the hub (`None`: a row that an older version wrote).
    MissingParent {
        parent: EventId,
        event: Option<Event>,
    },
    /// A `Base` record says that the file's text changed under the editor, and the store's text of the document holds or
    /// gets events that were not made on it: the store's text is not to be read.
    Diverged,
    /// An event under an id that another event has, or a later one of its journal that stands on it: the whole event,
    /// which is nowhere else in the hub.
    Clash { event: Event },
    /// An event whose `Base` has no version in the store, or one that names such an event. It does not go into the stream;
    /// the row keeps the whole event.
    Unanchored { event: Event },
    /// The typing of a file that the hub keeps no text of (secret, ignored by git, or not known): the reason, and no
    /// text. The typing is in the editor's journal until the save, and then in the file.
    Private { why: String },
}

impl BadWhy {
    /// The reason, the event and how long the text is, for a log. Never the text: a log is a copy that nobody removes.
    pub fn without_text(&self) -> String {
        let of = |e: &Event| {
            let chars = match &e.op {
                Op::Insert { text, .. } | Op::Delete { text, .. } => text.chars().count(),
                _ => 0,
            };
            format!("event {:?}, {chars} characters", e.id)
        };
        match self {
            BadWhy::Undecodable { why, bytes } => {
                format!(
                    "no record that the hub can take ({why}), {} bytes",
                    bytes.len()
                )
            }
            BadWhy::MissingParent { parent, event } => match event {
                Some(e) => format!("the parent {parent:?} is missing: {}", of(e)),
                None => format!("the parent {parent:?} is missing"),
            },
            BadWhy::Diverged => "the file changed under the editor".to_owned(),
            BadWhy::Clash { event } => format!("an id that another event has: {}", of(event)),
            BadWhy::Unanchored { event } => format!("no version to stand on: {}", of(event)),
            BadWhy::Private { why } => why.clone(),
        }
    }
}

/// What a restart finds: the events the file does not hold, and each writer's next event number.
#[derive(Debug, Default)]
pub struct Unsaved {
    /// The events after the last `Base` record, in order: what a restart replays, on a text with the hash `base`.
    pub events: Vec<Event>,
    /// The unsaved events before it, in order. The text of the events after it does not hold them: they are not replayed.
    pub aside: Vec<Event>,
    /// The hash of the text that `events` were made on. `None`: no record says, so they are replayed on no text.
    pub base: Option<[u8; 32]>,
    /// The texts that the file got since and that the document took, in order: the file has the last one, and not the text
    /// with the hash `base`.
    pub disk: Vec<Taken>,
    /// The git head by the last record that says it.
    pub head: Option<Head>,
    /// The document's file, by the last `Base` that names one.
    pub path: Option<PathBuf>,
    pub seqs: BTreeMap<WriterId, u64>,
    /// Set when the restart found a save that reached the file but has no `Saved` record: the event it reached. The
    /// caller writes the `Saved` record that was missing.
    pub resolved: Option<Option<EventId>>,
    /// The steps that `events` hold, each by the id of its first event.
    pub steps: BTreeMap<EventId, Step>,
    /// The text the last [`Record::Text`] gave. With `since` on it, it is the text with the hash `base`.
    pub text: Option<Vec<u8>>,
    /// The events after `text` that a save wrote, in order.
    pub since: Vec<Event>,
    /// Set when `text` is itself not saved ([`Whole`]): what the file had, and the last event the text has.
    pub over: Option<Over>,
    /// The journal has some text of the document, saved or not.
    pub has_text: bool,
}

impl Unsaved {
    /// Whether there is any text that the file does not have.
    pub fn is_some(&self) -> bool {
        !self.events.is_empty() || !self.aside.is_empty() || self.over.is_some()
    }

    /// The text that `events` stand on; none when the journal does not have it, or has another one than it says.
    pub fn base_text(&self) -> villa::Result<Option<vefr::Buffer>> {
        let Some(text) = &self.text else {
            return Ok(None);
        };
        let mut text = vefr::Buffer::from_bytes(text);
        for (edit, stamp) in self.since.iter().filter_map(Event::edit) {
            text.apply(edit, stamp)?;
        }
        let is = content_hash_of(text.rope().chunks());
        Ok(self.base.is_none_or(|base| base == is).then_some(text))
    }

    /// The document's text now, exactly as its editor has it; none when the journal does not say it: the text that the
    /// events stand on is not there, or unsaved text was set aside.
    pub fn draft(&self) -> villa::Result<Option<Draft>> {
        if !self.aside.is_empty() {
            return Ok(None);
        }
        let Some(mut text) = self.base_text()? else {
            return Ok(None);
        };
        let file = match (&self.over, self.disk.last(), self.base) {
            (Some(over), ..) => over.file,
            (None, Some(taken), _) => Some(taken.file),
            (None, None, Some(base)) => Some(base),
            (None, None, None) => Some(content_hash_of(text.rope().chunks())),
        };
        for (edit, stamp) in self.events.iter().filter_map(Event::edit) {
            text.apply(edit, stamp)?;
        }
        Ok(Some(Draft {
            text: text.rope().to_vec()?,
            file,
        }))
    }
}

/// The text of a document that is not in its file ([`Unsaved::draft`]), and what it stands on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub text: Vec<u8>,
    /// The hash of the text that the file had when the document last read or wrote it; none: there was no file.
    pub file: Option<[u8; 32]>,
}

/// A text of the file that the document took while it had unsaved text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taken {
    pub file: [u8; 32],
    /// What changed in the file, from the text that it had before.
    pub edits: Vec<StepEdit>,
    /// The first event of the step that the document's own text took of it.
    pub step: Option<EventId>,
    /// git may have written the text before it said its branch.
    pub git: Option<GitAtWork>,
}

/// The unsaved text that a journal started again with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Over {
    /// The hash of what the file had when the document last read or wrote it.
    pub file: Option<[u8; 32]>,
    pub upto: Option<EventId>,
}

/// One document's journal read to its end: what [`Journal::read_unsaved`] answers and what [`Journal::retire`] keeps.
#[derive(Default)]
struct Fold {
    out: Unsaved,
    /// The events after the last `Base`, each with its segment.
    events: Vec<(u32, Event)>,
    /// The segment of the first event that was set aside.
    aside_from: Option<u32>,
    /// The last `Saving` with no `Saved` after it.
    pending: Option<(Option<EventId>, [u8; 32])>,
    /// The segments of the last `Text` that the events stand on, and of the last record that names the document's file.
    text_from: Option<u32>,
    path_from: Option<u32>,
}

impl Fold {
    fn read(b: &saman::Blocking, dir: &Path) -> villa::Result<Fold> {
        let mut f = Fold::default();
        for num in segments_in(b, dir)? {
            for item in Segment::reader(b, dir, &seg_name(num), 0) {
                f.step(num, item?.1);
            }
        }
        Ok(f)
    }

    /// One record of segment `num`.
    fn step(&mut self, num: u32, record: Record) {
        self.out.has_text |= matches!(
            &record,
            Record::Event(_)
                | Record::Applied(_)
                | Record::Step(_)
                | Record::Text { .. }
                | Record::Whole(_)
                | Record::Disk(_)
        );
        match record {
            Record::Event(ev) | Record::Applied(ev) => {
                let n = self.out.seqs.entry(ev.id.writer).or_insert(0);
                *n = (*n).max(ev.id.seq + 1);
                self.events.push((num, ev));
            }
            Record::Base {
                hash, path, head, ..
            } => {
                if let Some((first, _)) = self.events.first() {
                    self.aside_from.get_or_insert(*first);
                }
                self.out
                    .aside
                    .extend(self.events.drain(..).map(|(_, ev)| ev));
                self.out.steps.clear();
                self.out.base = Some(hash);
                self.out.head = head;
                // the text before it is that of another base
                self.out.text = None;
                self.out.over = None;
                self.out.since.clear();
                self.out.disk.clear();
                self.text_from = None;
                self.names(num, path);
                self.pending = None;
            }
            Record::Saving {
                upto,
                hash,
                seqs,
                head,
                ..
            } => {
                merge_seqs(&mut self.out.seqs, &seqs);
                self.pending = Some((upto, hash));
                self.out.head = head;
            }
            Record::Saved { upto, seqs, .. } => {
                merge_seqs(&mut self.out.seqs, &seqs);
                self.saved(upto);
            }
            Record::Step(step) => self.took(num, step),
            Record::Text { text, path, .. } => {
                self.out.text = Some(text);
                self.out.since.clear();
                self.text_from = Some(num);
                self.names(num, path);
            }
            Record::Whole(w) => {
                merge_seqs(&mut self.out.seqs, &w.seqs);
                // the text has them
                self.events.clear();
                self.out.steps.clear();
                self.out.since.clear();
                self.out.disk.clear();
                self.out.base = Some(w.hash);
                self.out.head = w.head;
                self.out.text = Some(w.text);
                self.out.over = Some(Over {
                    file: w.file,
                    upto: w.upto,
                });
                self.text_from = Some(num);
                self.names(num, w.path);
            }
            Record::Disk(d) => self.disk(num, *d),
            Record::Snapshot(_) | Record::Seal(_) | Record::End => {}
        }
    }

    fn took(&mut self, num: u32, step: Step) {
        merge_seqs(
            &mut self.out.seqs,
            &[(step.first.writer, step.last().seq + 1)],
        );
        self.events
            .extend(step.events().into_iter().map(|ev| (num, ev)));
        self.out.steps.insert(step.first, step);
    }

    /// The document took another text of the file.
    fn disk(&mut self, num: u32, record: DiskRecord) {
        let DiskRecord { disk: d, git } = record;
        let first = d.step.as_ref().map(|s| s.first);
        if let Some(step) = d.step {
            self.took(num, step);
        }
        self.pending = None;
        self.out.head = d.head;
        self.names(num, d.path);
        if d.clean {
            // the text is the file's, so nothing up to here is unsaved
            self.out
                .since
                .extend(self.events.drain(..).map(|(_, ev)| ev));
            self.out.steps.clear();
            self.out.disk.clear();
            self.out.base = Some(d.file);
            return;
        }
        if let Some(over) = &mut self.out.over {
            over.file = Some(d.file);
        }
        self.out.disk.push(Taken {
            file: d.file,
            edits: d.edits,
            step: first,
            git,
        });
    }

    /// A record of segment `num` that may name the document's file.
    fn names(&mut self, num: u32, path: Option<PathBuf>) {
        if path.is_some() {
            self.out.path = path;
            self.path_from = Some(num);
        }
    }

    /// The pending save reached the file: what it wrote is dropped, and the events after it stand on its text.
    fn saved(&mut self, upto: Option<EventId>) {
        let hash = self.pending.take().map(|(_, hash)| hash);
        let at = upto.and_then(|id| self.events.iter().position(|(_, e)| e.id == id));
        if let Some(i) = at {
            for (_, ev) in self.events.drain(..=i) {
                self.out.steps.remove(&ev.id);
                self.out.since.push(ev);
            }
        } else if let Some(over) = &mut self.out.over
            && over.upto != upto
        {
            // a save of a text from before the one that the journal started again with: that one is still not saved
            over.file = hash.or(over.file);
            return;
        }
        self.out.over = None;
        self.out.disk.clear();
        if hash.is_some() {
            self.out.base = hash;
        }
    }
}
