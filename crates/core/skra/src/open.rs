//! The open path: a checkpoint (one read of a snapshot record, or the map of a file) plus a tail replay of at most 127
//! events. The hub runs this open (materialise, `streams/text`); the editor opens a file with its own journal and never
//! asks the hub's store.

use crate::checkpoint::{Checkpoint, IndexSource, file_stamp};
use crate::event::{DocId, Op, Record, Version};
use crate::segment::Segment;

/// A document as opened: its text, the version of its last event, and how many events were replayed.
pub struct Opened {
    pub buffer: vefr::Buffer,
    pub version: Version,
    pub replayed: u32,
}

/// Opens `doc` from `seg`: from its latest checkpoint in `idx` (else from the start), replaying the document's events
/// after it. `Conflict` when a `File` checkpoint's file changed since it was saved (the ingest step takes it from
/// there).
pub fn open_document(
    b: &saman::Blocking,
    seg: &Segment,
    idx: &dyn IndexSource,
    doc: DocId,
) -> villa::Result<Opened> {
    let (from, mut buffer, mut version) = match idx.checkpoint_before(doc) {
        None => (0, vefr::Buffer::from_bytes(b""), Version::default()),
        Some((from, Checkpoint::Text { snapshot_off })) => {
            let snap = match seg.records_from(b, snapshot_off).next() {
                Some(Ok((_, Record::Snapshot(s)))) => s,
                Some(Err(e)) => return Err(e),
                _ => {
                    return Err(villa::Error::invalid(
                        "a checkpoint does not point at a snapshot record",
                    ));
                }
            };
            let text = snap
                .docs
                .iter()
                .find(|(d, ..)| *d == doc)
                .map(|(_, _, _, t)| t.as_str())
                .ok_or_else(|| villa::Error::not_found("the snapshot has no such document"))?;
            (from, vefr::Buffer::from_bytes(text.as_bytes()), snap.at)
        }
        Some((
            from,
            Checkpoint::File {
                path,
                mtime_ns,
                len,
            },
        )) => {
            if file_stamp(b, &path)? != (mtime_ns, len) {
                return Err(villa::Error::conflict(
                    "the file changed since the document was saved",
                ));
            }
            (
                from,
                vefr::Buffer::open_mapped(b, &path)?,
                Version::default(),
            )
        }
    };
    let mut replayed = 0u32;
    for item in seg.records_from(b, from) {
        let (_, rec) = item?;
        let Record::Event(ev) = rec else { continue };
        let edit = match &ev.op {
            Op::Insert { doc: d, pos, text } if *d == doc => vefr::Edit {
                at: *pos,
                del: 0,
                ins: text.clone(),
            },
            Op::Delete {
                doc: d, pos, len, ..
            } if *d == doc => vefr::Edit {
                at: *pos,
                del: *len,
                ins: String::new(),
            },
            _ => continue,
        };
        buffer.apply(
            edit,
            vefr::Stamp {
                writer: vefr::WriterKey(ev.id.writer.0),
                seq: ev.id.seq,
            },
        )?;
        version = Version(vec![ev.id]);
        replayed += 1;
    }
    Ok(Opened {
        buffer,
        version,
        replayed,
    })
}
