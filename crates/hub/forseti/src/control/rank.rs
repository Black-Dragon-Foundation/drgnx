//! Which job to act on (the allocator design, 5.3.5): lowest priority first, then the youngest, then the one acted on
//! fewer times. A job near its end waits unless it is the only one; a protected job is never named by a kill.

use crate::model::JobId;

use super::{Facts, Knobs, Running};

/// The jobs that may be acted on, in the order to act. SKIP names jobs to leave out; KILL leaves out the protected
/// jobs too (shed, freeze and the one-job kill; a slow may name them). A frozen job is never a target.
pub(super) fn order<'a>(
    _f: &'a Facts,
    _k: &Knobs,
    _skip: &[JobId],
    _kill: bool,
) -> Vec<&'a Running> {
    vec![]
}
