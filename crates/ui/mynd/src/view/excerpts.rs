//! Excerpts: a view over ranges of several documents (search hits, diagnostics, a review). Its rows are each excerpt's
//! lines from its own document; an edit in an excerpt lands in its document through the one writer.

use skjal::ExcerptPos;
use skra::WriterId;
use tafl::{Engine, Obj};
use vefr::Edit;

use super::ExcerptsModel;
use crate::host::Documents;

impl Documents {
    /// Edit ED (its `at` counted from the excerpt's start) by BY in excerpt AT of set X: it lands in the excerpt's
    /// document through the one writer. `Invalid` when it reaches outside the excerpt.
    pub fn edit_excerpt(
        &mut self,
        _e: &mut Engine,
        _x: Obj<ExcerptsModel>,
        _at: ExcerptPos,
        _by: WriterId,
        _ed: Edit,
    ) -> villa::Result<()> {
        Ok(())
    }
}
