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
        b: &saman::Blocking,
        e: &mut Engine,
        x: Obj<ExcerptsModel>,
        at: ExcerptPos,
        by: WriterId,
        ed: Edit,
    ) -> villa::Result<()> {
        let n = self
            .text
            .sets
            .get(&x.key())
            .ok_or_else(|| villa::Error::not_found("That excerpt set is not open."))?
            .n;
        let (doc, range) = {
            let st = self.text.store.state();
            st.set(n)?.range(at.0, &st.docs)?
        };
        if ed.at + ed.del > range.end - range.start {
            return Err(villa::Error::invalid(
                "The edit reaches outside its excerpt.",
            ));
        }
        let ed = Edit {
            at: range.start + ed.at,
            ..ed
        };
        self.write_text(b, e, doc, by, vec![ed], None).map(|_| ())
    }
}
