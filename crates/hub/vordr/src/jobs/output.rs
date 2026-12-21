//! The rules of the stage keys of unit keys (`keys`, `build`, `view-extra`, `view-extra-all`, `view-git`): a stage with
//! `keys = "output"` has an exact key (the build's programs and the unit's view), so a declared key has no use on it; a
//! stage with `keys = "declared"` has no view to set.

use super::{Cx, JobPack};

impl JobPack {
    /// The rules of the stage keys of unit keys.
    pub(super) fn check_output(&self, _cx: &mut Cx) {}
}
