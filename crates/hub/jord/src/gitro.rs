//! A `git = "ro"` job's git dir and the mirror objects it borrows (docs/develop/sleipnir.md, "Sync"). It lives here, in
//! neither `sync` (which makes the dir: `sync::slot::git_ro`) nor `linux` (whose podman argv mounts it), because each of
//! the two builds without the other.

use std::path::PathBuf;

/// Where a `git = "ro"` job sees the mirror's `objects` folder (read only): what its git dir's alternates name.
pub const GIT_OBJECTS_INSIDE: &str = "/gitobjects";

/// A `git = "ro"` job's git dir, made by `sync::slot::git_ro`, with the mirror's objects folder it borrows: both are
/// mounted read only into the job's container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitRo {
    /// The read-only git dir, outside the slot.
    pub dir: PathBuf,
    /// The mirror's `objects` folder, which the dir's alternates reach at [`GIT_OBJECTS_INSIDE`].
    pub objects: PathBuf,
}
