//! skra (*skra*, a record, a roll): the event format, the framing, the append-only segment log, the editor's per-document
//! journal, checkpoints and the open path.
//!
//! - `event`: the records (events, snapshots, seals) and their encoding, format 1; `frame`: the framing with a CRC.
//! - `segment`: one file of framed records; `append` never waits on the disk (one syncer thread per process batches the
//!   writes). `journal`: the editor's per-document journal, the editor its one writer; the hub only reads it.
//! - `step`: what one key press does at every cursor, as one record of the journal.
//! - `kept`: the texts that left their window, one file for each, beside the journals.
//! - `checkpoint` and `open`: a checkpoint every 128 events of a document, so an open replays at most 127.
//! - [`history`]: the older changes of files, in packs, for undo through saves and restarts.
//! - [`pieces`]: what was copied, cut and killed, with a log of its own (`docs/develop/clipboard.md`).
//! - [`places`]: the windows, the tabs and the places in them, for the next start (`docs/develop/restore.md`).
//!
//! Depends on no SQLite and no hub crate, so the UI side may use it. Docs: `docs/develop/streams.md`.

mod checkpoint;
mod event;
mod frame;
pub mod history;
mod journal;
mod kept;
mod open;
pub mod pieces;
pub mod places;
mod segment;
mod step;
mod syncer;

pub use checkpoint::{
    CHECKPOINT_EVERY, Checkpoint, DocIndex, IndexSource, file_stamp, write_checkpoint,
};
pub use event::{
    Disk, DiskRecord, DocId, Event, EventId, FLAG_REDACTED, FORMAT_VERSION, GitAtWork, Head, Op,
    REDACTED, Record, Seal, Snapshot, StreamId, TaskId, Version, Whole, WriterId, content_hash,
    content_hash_of, decode, encode, redact_payload, text_span,
};
pub use frame::{FRAME, frame, unframe};
pub use journal::{
    Aside, BadRecord, BadWhy, Begin, Draft, Intake, Journal, JournalPos, Keep, Mark, MarkWhat,
    Over, Probe, SEGMENT_BYTES, Settled, Start, Taken, TextOf, Unsaved, doc_id_of,
};
pub use kept::{KeptBase, KeptHead, KeptId, KeptList, KeptText, KeptWithText, WhyKept};
pub use open::{Opened, open_document};
pub use segment::{Records, Segment, Told, Trouble, refuse_writes_under};
pub use step::{Caret, Made, Step, StepEdit, StepKind};
pub use syncer::{BATCH, BATCH_WAIT, flush as flush_queued, hold_writes_until_flush};
