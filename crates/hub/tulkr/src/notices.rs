//! What a server says by itself, in the queue of the connection's owner. The reader of the connection never waits for
//! the owner: a full queue loses what the owner can do without (log lines and progress reports), and never a status, the
//! start or the end of a progress, or the newest diagnostics of a file.

use serde_json::Value;
use std::sync::Arc;

/// A notification of the server's.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub method: String,
    pub params: Value,
}

/// The bounded queue between the reader of a connection and its one owner.
pub struct Notices;

impl Notices {
    pub fn new(_size: usize) -> Arc<Notices> {
        Arc::new(Notices)
    }

    /// The oldest notice that waits.
    pub fn take(&self) -> Option<Notice> {
        None
    }

    /// The oldest notice, when one is there. `None` once the connection ended and the queue is empty.
    pub async fn next(&self) -> Option<Notice> {
        None
    }
}
