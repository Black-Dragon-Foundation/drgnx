//! The store's errors as tool errors ([`mimir::Fail`]).

use mimir::Fail;
use norn::store::CoordError;

/// E as a tool's error.
pub(crate) fn of_coord(e: CoordError) -> Fail {
    let message = e.to_string();
    match e {
        CoordError::NotReady(_) | CoordError::Sql(_) => Fail::failed(message),
        CoordError::Busy => Fail::retry(format!("{message}: call again in a few seconds")),
        CoordError::Missing(_) => Fail::not_found(message),
        CoordError::Conflict(_) => Fail::conflict(format!("{message}: read it again, then decide")),
        CoordError::Refused(_) => Fail::refused(message),
    }
}
