//! One folder watched by the OS, for a command that waits on a file. STUB: every wait ends at its bound.

use std::path::Path;
use std::time::Duration;

/// What a wait came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// Something in the folder changed: the reader looks again.
    Word,
    /// The watched process ended.
    Exited,
    /// The bound passed first.
    Bound,
}

/// The watch on one folder, and optionally on one process.
pub struct Folder {}

impl Folder {
    /// Watch DIR (the folder, not its tree). With EXIT, the end of that process (watched for at most the given bound)
    /// is a word too. Made before the first look, so no change in between is missed.
    pub fn of(_dir: &Path, _exit: Option<(i32, Duration)>) -> villa::Result<Folder> {
        Ok(Folder {})
    }

    /// Wait for a word, up to WITHIN.
    pub fn word(&self, _b: &saman::Blocking, _within: Duration) -> Heard {
        Heard::Bound
    }
}
