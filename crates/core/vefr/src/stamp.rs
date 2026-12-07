//! Edit stamps: who made an edit and which of that writer's edits it was, and the edit as a value that can be emitted
//! (for the journal) and applied again (on a copy, or from another writer).

/// The 16 bytes that name a writer. `skra::WriterId` wraps the same bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WriterKey(pub [u8; 16]);

/// One edit's identity: the writer and that writer's own sequence number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Stamp {
    pub writer: WriterKey,
    pub seq: u64,
}

/// A replacement in chars: `del` chars from `at` are replaced by `ins`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Edit {
    pub at: usize,
    pub del: usize,
    pub ins: String,
}

/// What [`crate::Buffer::apply`] did: the stamp, the edit, the text it removed (what `skra`'s `Delete` carries), and
/// the buffer's local version after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    pub stamp: Stamp,
    pub edit: Edit,
    pub deleted: String,
    pub local_version: u64,
}
