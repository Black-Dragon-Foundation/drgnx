//! A job moved off a runner where it was frozen: the runner its next attempt tries first. The freezes themselves are the
//! runner's controller's (allocator design, 5.3.5): the hub records them (`froze`, `thawed`) and never thaws one.

use super::*;

/// A runner that the attempt after attempt AFTER tries first ([`Placement::try_first`]): a preference, never a pin. It
/// holds only while the job's attempt is still AFTER, so the placing of the next attempt ends it with no write, and a
/// runner that can't take the job (down, refused, full) leaves the job free to go where it may (audit finding 6).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TryFirst {
    pub runner: String,
    pub after: u32,
}
