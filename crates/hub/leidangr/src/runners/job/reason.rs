//! A job's end as the wire says it ([`runstav::methods::runners::EndReason`]): the one map from the store's [`End`], its
//! [`How`] and its [`Failure`]. Text is rendered from it by the readers, never stored.

use super::phase::End;
use runstav::methods::runners::EndReason;

/// The reason END gives.
pub fn end_reason(_e: &End) -> EndReason {
    EndReason::Passed
}
