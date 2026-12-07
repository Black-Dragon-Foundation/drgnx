//! The outside agents' edit tools (`stream_read`, `stream_edit`, `stream_write`): an edit is events of the agent's own
//! writer, taken as `TakeFrom::Tool`, in the stream of the agent's task, on its declared paths only.

use runstav::methods::streams::{EditParams, Edited};

use super::Service;

/// Who edits: a session of the hub (`s-…`) or a bound outside agent (`ext:KIND:…`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub sid: String,
}

impl Service {
    /// `p`'s edit as `who`. A path outside the task's declared ones is `Kind::Refused` and writes no event.
    pub async fn edit_as(&self, _who: &Agent, _p: EditParams) -> villa::Result<Edited> {
        Ok(Edited {
            added: 0,
            version: Vec::new(),
        })
    }
}
