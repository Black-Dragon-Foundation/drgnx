//! The editor's per-document journal: `<root>/<doc as 16 hex digits>/NNNN.seg`, a run of segments.
//!
//! **One writer:** only the editor writes, rotates and removes its journal. The hub only reads it (`read_from`) and
//! records the position it took in its own store. A segment is removed only when the hub has taken all of it **and** its
//! document is saved or closed, so a restart restores unsaved text from the journal alone.
//!
//! `append` never waits on the disk or on a reader (it hands the frame to the syncer thread); a reader that holds the
//! file open and reads nothing costs the writer nothing.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::event::{DocId, Event, EventId, Record};
use crate::segment::Segment;

/// A segment is full at this many bytes; the next record starts the next segment.
pub const SEGMENT_BYTES: u64 = 8 << 20;

/// A position in a journal: a segment number and a byte offset in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JournalPos {
    pub segment: u32,
    pub offset: u64,
}

struct Cur {
    num: u32,
    seg: Segment,
}

pub struct Journal {
    dir: PathBuf,
    cur: Mutex<Cur>,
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

fn doc_dir(root: &Path, doc: DocId) -> PathBuf {
    root.join(format!("{:016x}", doc.0))
}

fn seg_name(n: u32) -> String {
    format!("{n:04}.seg")
}

/// The numbers of the segments in `dir`, ascending (a missing folder has none).
fn segments_in(dir: &Path) -> villa::Result<Vec<u32>> {
    let rd = match std::fs::read_dir(dir) {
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

impl Journal {
    /// Opens the journal of `doc` under `root`: its last segment (a torn tail cut), or a first one.
    pub fn open(root: &Path, doc: DocId) -> villa::Result<Journal> {
        let dir = doc_dir(root, doc);
        std::fs::create_dir_all(&dir)?;
        let num = segments_in(&dir)?.last().copied().unwrap_or(0);
        let seg = Segment::open(&dir, &seg_name(num))?;
        Ok(Journal {
            dir,
            cur: Mutex::new(Cur { num, seg }),
        })
    }

    /// Queues `ev`. Never waits on the disk.
    pub fn append(&self, ev: &Event) -> villa::Result<()> {
        let mut cur = saman::lock(&self.cur);
        if cur.seg.next_offset() >= SEGMENT_BYTES {
            let num = cur.num + 1;
            cur.seg = Segment::open(&self.dir, &seg_name(num))?;
            cur.num = num;
        }
        cur.seg.append(&Record::Event(ev.clone()))?;
        Ok(())
    }

    /// Writes the save point of `doc`: its file holds the text up to the event `upto` (the last event of the journal when
    /// the save took the text; events appended since come after the record and stay unsaved). Starts the next segment,
    /// so the segments before it can be retired once the hub has taken them. Never waits on the disk.
    pub fn mark_saved(&self, doc: DocId, upto: Option<EventId>) -> villa::Result<()> {
        let mut cur = saman::lock(&self.cur);
        cur.seg.append(&Record::Saved { doc, upto })?;
        let num = cur.num + 1;
        cur.seg = Segment::open(&self.dir, &seg_name(num))?;
        cur.num = num;
        Ok(())
    }

    /// The events of `doc` that the file does not hold, in order: what a restart replays on the file's text. At a save
    /// point, the events up to its `upto` are dropped (an `upto` not among the events read was dropped by an earlier
    /// point or retired: nothing more goes); a journal with no save point gives all of its events.
    pub fn read_unsaved(root: &Path, doc: DocId) -> villa::Result<Vec<Event>> {
        let dir = doc_dir(root, doc);
        let mut events = Vec::new();
        for num in segments_in(&dir)? {
            for item in Segment::reader(&dir, &seg_name(num), 0) {
                match item?.1 {
                    Record::Event(ev) => events.push(ev),
                    Record::Saved { upto, .. } => {
                        if let Some(i) = upto.and_then(|id| events.iter().position(|e| e.id == id))
                        {
                            events.drain(..=i);
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(events)
    }

    /// Waits until everything appended so far is on disk (shutdown; a save).
    pub fn sync(&self) -> villa::Result<()> {
        let seg = saman::lock(&self.cur).seg.clone();
        seg.sync()
    }

    /// Where the next event goes: the writer's position.
    pub fn pos(&self) -> JournalPos {
        let cur = saman::lock(&self.cur);
        JournalPos {
            segment: cur.num,
            offset: cur.seg.next_offset(),
        }
    }

    /// The events on disk from `from`, and the position after the last one: a reader's call (the hub's). A torn tail
    /// that the writer has not finished is not an event yet.
    pub fn read_from(
        root: &Path,
        doc: DocId,
        from: JournalPos,
    ) -> villa::Result<(Vec<Event>, JournalPos)> {
        let dir = doc_dir(root, doc);
        let mut events = Vec::new();
        let mut pos = from;
        for num in segments_in(&dir)?
            .into_iter()
            .filter(|n| *n >= from.segment)
        {
            let start = if num == from.segment { from.offset } else { 0 };
            let mut it = Segment::reader(&dir, &seg_name(num), start);
            for item in it.by_ref() {
                if let (_, Record::Event(ev)) = item? {
                    events.push(ev);
                }
            }
            pos = JournalPos {
                segment: num,
                offset: it.next_offset(),
            };
        }
        Ok((events, pos))
    }

    /// Removes the whole segments before `taken.segment`, when `saved` (the document is saved or closed). The segment
    /// being written is never removed. Returns how many were removed. The editor is the journal's one remover.
    pub fn retire_upto(&self, taken: JournalPos, saved: bool) -> villa::Result<u32> {
        if !saved {
            return Ok(0);
        }
        let current = saman::lock(&self.cur).num;
        let dir = eitri::open_path(&self.dir, eitri::Kind::Dir)?;
        let mut removed = 0;
        for num in segments_in(&self.dir)? {
            if num < taken.segment && num < current {
                eitri::remove_beneath(
                    std::os::fd::AsFd::as_fd(&dir.fd),
                    Path::new(&seg_name(num)),
                )?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}
