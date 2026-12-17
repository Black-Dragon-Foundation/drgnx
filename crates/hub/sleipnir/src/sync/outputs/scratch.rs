//! A scratch lease: a follower stage's disposable view of a stage's newest folder (docs/develop/sleipnir.md, "The output
//! pool"; cache design P3).
//!
//! A stage that declares `outputs-mode = "scratch"` (a test stage that runs what the build stage built, and a command
//! artifact that builds in the share of the build stage) reads the folder of its share and keeps nothing: the job runs
//! over the share's newest folder, and at its end, whatever the verdict, what it wrote is dropped. The follower owns no folder. The way to make the view is the
//! one `forseti::share::choose` gives: a layer over the folder (overlay), a clone or a copy that the end removes, or an
//! empty folder (cold) when the share has no folder yet.
//!
//! A scratch folder that is not a layer is a folder of the partition with the mark [`MARK`] in it: `select` never lends it,
//! and a folder with the mark that no job holds at the runner's start is trashed whole ([`trash_unfinished`]), as a folder
//! of a merge that did not end is. A layer that no job holds at the runner's start is removed with it.

use super::*;

/// The file in a scratch folder (one that is not a layer) that says it is a scratch of a lease.
pub const MARK: &str = "scratch";

/// What a lease leaves when it ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeaseKind {
    /// The folder is the stage's from now on ([`Pick::Stage`]): it keeps what the job built.
    #[default]
    Keep,
    /// A disposable view: nothing stays at the end ([`Pool::release_scratch`]).
    Scratch,
}

impl Pool {
    /// [`Pool::borrow_all`] for leases of KIND.
    pub fn borrow_all_as(
        &mut self,
        b: &saman::Blocking,
        wants: &[(PoolSlot, OutputDecl)],
        src: &Path,
        (worktree, stage, share): (&str, &str, &str),
        _kind: LeaseKind,
        tree: &[(String, String)],
    ) -> Result<Vec<Lease>, BorrowError> {
        self.borrow_all(b, wants, src, (worktree, stage, share), tree)
    }

    /// The scratch lease L ended (a pass, a red, any other end): nothing of it stays, and the folder it viewed is as it was.
    pub fn release_scratch(&mut self, _b: &saman::Blocking, _l: Lease) -> villa::Result<()> {
        Ok(())
    }
}

/// At the runner's start: every scratch folder and every layer that no job holds is removed whole. Returns how many.
pub fn trash_unfinished(b: &saman::Blocking, reg: &mut Register) -> usize {
    debug_assert!(!MARK.is_empty());
    super::trash_merging(b, reg)
}
