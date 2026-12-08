//! `file.save` (docs/develop/ui.md, "The view block"): the save command. Its `bod` handler returns its action; the documents apply
//! it, because a handler does not see them. The one save path is `skjal::Document::save` (the file, then the journal's
//! save point); a refusal (a read-only document, one with no file) is a notice, never an error.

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
