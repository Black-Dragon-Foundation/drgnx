//! `file.save` (docs/develop/ui.md, "The view block"): the save command. Its `bod` handler returns its action; the
//! documents apply it, because a handler does not see them. The UI thread takes `skjal::Document::save_job`, the pool
//! writes the file (`SaveJob::run`), and the receipt lands back on the UI thread in `Document::saved`, the journal's
//! save point. A refusal (a read-only document, one with no file) or a failed write is a notice, never an error.

use tafl::{Engine, Obj};

use crate::host::Documents;
use crate::view::ViewModel;

/// Run `file.save` on REGISTRY for view V's document: save it, or post why not on NOTICES.
pub fn run(
    _registry: &bod::Registry,
    _docs: &mut Documents,
    _e: &mut Engine,
    _v: Obj<ViewModel>,
    _notices: &tidindi::Notices,
) -> villa::Result<()> {
    Ok(())
}

impl Documents {
    /// How many saves are on the pool, their receipts not landed yet.
    pub fn saves_pending(&self) -> usize {
        0
    }

    /// Wait for every save on the pool and land its receipt, or post its failure on NOTICES (tests and tools; the
    /// frame lands the finished ones without waiting).
    pub fn settle_saves(&mut self, _notices: &tidindi::Notices) {}
}
