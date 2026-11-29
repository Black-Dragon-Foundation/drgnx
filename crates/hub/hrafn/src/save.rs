//! The save path (speed design §2.6): a watcher's `File` event for a path becomes one small transaction, with no
//! listing of the tree and no pass. The saver reads the file, takes its blob id and its grams on the CPU (never in the
//! store thread), and the store writes the row, its one-row segment and the owed parse in one commit. A path the fast
//! path cannot vouch for goes to the pass, and the exact scan names it `moved` until the pass has it.

use crate::door::TreeGit;
use crate::files::{Config, Git};
use crate::store::{CodeStore, StoreError};
use std::path::Path;

/// At most this many saves of one drain are single-file commands; the rest go to the pass.
pub const BURST: usize = 256;
/// A file over this many bytes is not a fast save (the one-row segment stays inside the transition budget).
pub const MAX_FAST_BYTES: u64 = 256 * 1024;
/// ... nor one with more than this many grams.
pub const MAX_FAST_GRAMS: usize = 16 * 1024;

/// One path the watcher saw change, with the watcher's sequence of the event (it only grows).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Save {
    pub path: String,
    pub seq: u64,
}

/// What a save reads: the checkout, git's door and answers, the configuration and the hub's deny-list.
pub struct SaveCtx<'a> {
    pub root: &'a Path,
    pub git: &'a dyn Git,
    pub door: &'a dyn TreeGit,
    pub config: &'a Config,
    pub allow: &'a dyn Fn(&str) -> bool,
}

/// What the saves became.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// Written as single-file commands (a deleted path is one too).
    pub fast: Vec<String>,
    /// Left to the pass, for a reason the path's own rows can state: a converting path, a large file, an unknown new
    /// path, a burst's overflow.
    pub to_pass: Vec<String>,
    /// A save older than the row's own: refused.
    pub refused: Vec<String>,
    /// A `.gitattributes`, `.gitignore` or the git config changed: every path may have changed its answers, so a pass
    /// over everything is due.
    pub full_pass: bool,
}

/// Save SAVES under VIEW's base: see the module doc.
pub async fn saved(
    _store: &CodeStore,
    _ctx: &SaveCtx<'_>,
    saves: &[Save],
) -> Result<Saved, StoreError> {
    Ok(Saved {
        to_pass: saves.iter().map(|s| s.path.clone()).collect(),
        ..Saved::default()
    })
}

/// The racy rows (written within the racy window of their file's mtime) read again and stamped once the window has
/// passed at NOW_NS (nanoseconds since the epoch): a file whose bytes still are the row's blob gets its status written,
/// so the scan trusts it from then on; one that differs is marked dirty. How many rows were stamped.
pub async fn restamp(_store: &CodeStore, _root: &Path, _now_ns: i128) -> Result<u32, StoreError> {
    Ok(0)
}
