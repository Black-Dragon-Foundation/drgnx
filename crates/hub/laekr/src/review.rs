//! `review/*` and `undo/*` (`docs/develop/review.md`): the review of an agent's changes and the undo of them.

use crate::host::Host;
use runstav::methods::Params;
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;

/// One call of the review or the undo.
pub async fn serve(_front: &dyn Host, _params: Params) -> Result<Value, Error> {
    Err(Error::new(
        ErrorCode::Internal,
        "the review and the undo of an agent's changes are not served by this hub yet",
    ))
}
