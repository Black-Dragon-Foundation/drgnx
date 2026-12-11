//! The measured scene of Review Focus 1, shared by the `#[ignore]`d bar (`tests/open.rs`) and the bench
//! (`benches/history_open.rs`): a saved 100 MB document with 200,000 events of history and a short tail since the save,
//! opened through the log and opened plain, in alternating order.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use skra::{
    Checkpoint, DocId, DocIndex, Event, EventId, Op, Record, Segment, Version, WriterId,
    file_stamp, open_document,
};

pub const DOC: DocId = DocId(1);
const W: WriterId = WriterId([4; 16]);

pub fn insert(seq: u64, text: &str) -> Event {
    Event {
        id: EventId { writer: W, seq },
        parents: Version::default(),
        task: None,
        time_ms: seq,
        op: Op::Insert {
            doc: DOC,
            pos: 0,
            text: text.to_string(),
        },
    }
}

pub struct Scene {
    pub seg: Segment,
    pub idx: HashMap<DocId, DocIndex>,
    pub file: PathBuf,
}

/// Writes the file (SIZE bytes), EVENTS events of history, the save (a `File` checkpoint), and 127 events since.
pub fn prepare(b: &saman::Blocking, dir: &Path, size: usize, events: u64) -> villa::Result<Scene> {
    let file = dir.join("doc.txt");
    let mut f = eitri::create_exclusive(b, &file, 0o600)?;
    let line = "a line of the saved document, with some text in it to read\n".repeat(1 << 10);
    for _ in 0..size / line.len() {
        f.write_all(line.as_bytes())?;
    }
    drop(f);
    let seg = Segment::open(b, dir, "s.seg")?;
    let mut idx: HashMap<DocId, DocIndex> = HashMap::new();
    let mut seq = 0;
    for _ in 0..events {
        seg.append(&Record::Event(insert(seq, "h")))?;
        seq += 1;
        idx.entry(DOC).or_default().note_event();
    }
    let (mtime_ns, len) = file_stamp(b, &file)?;
    idx.entry(DOC).or_default().push(
        seg.next_offset(),
        Checkpoint::File {
            path: file.clone(),
            mtime_ns,
            len,
        },
    );
    for _ in 0..127 {
        seg.append(&Record::Event(insert(seq, "t")))?;
        seq += 1;
        idx.entry(DOC).or_default().note_event();
    }
    seg.sync(b)?;
    Ok(Scene { seg, idx, file })
}

/// One rep: seconds to open plain and through the log, the order alternating with REP. NOW is the caller's clock in
/// seconds (a timing test or a bench; this file reads no clock).
pub fn rep(
    b2: &saman::Blocking,
    s: &Scene,
    rep: usize,
    now: &dyn Fn() -> f64,
) -> villa::Result<(f64, f64)> {
    let plain = || -> villa::Result<f64> {
        let t = now();
        let b = vefr::Buffer::open_mapped(b2, &s.file)?;
        let took = now() - t;
        drop(b);
        Ok(took)
    };
    let logged = || -> villa::Result<f64> {
        let t = now();
        let o = open_document(b2, &s.seg, &s.idx, DOC)?;
        let took = now() - t;
        drop(o);
        Ok(took)
    };
    if rep.is_multiple_of(2) {
        let p = plain()?;
        Ok((p, logged()?))
    } else {
        let l = logged()?;
        Ok((plain()?, l))
    }
}
