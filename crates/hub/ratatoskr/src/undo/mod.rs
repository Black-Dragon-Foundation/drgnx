//! Going back and forking, on the streams (`docs/develop/streams.md`, "What replaced the edit history"): the hub's side of
//! `history/revert/*`, `history/fork`, `history/fork/drop`, `history/compare`, `history/take` and `history/redo`. The text
//! the streams hold of each file is theirs (`streams::revert`, `streams::branches`); this module keeps the files, the
//! checkpoints and the trees right beside them.
//!
//! - [`origin`]: whose version a change is (pure): the hub's write, the watcher's event about it and a rescan are one.
//! - [`tree`]: what may be written into an agent's tree, a commit there inside its sandbox, and a fork's tree.
//! - [`revert`]: revert to here, the `history/revert/*` methods over the pure order in `revert_core`.
//! - [`branches`]: fork from here and the branches it makes.

pub mod branches;
pub mod origin;
pub mod revert;
pub(crate) mod revert_core;
pub mod tree;

/// What a revert or a redo leaves at a path.
pub(crate) enum Left {
    /// The file is gone.
    Gone,
    /// A link (the streams hold no text of it).
    Link,
    /// A file's bytes.
    Bytes(Vec<u8>),
}
