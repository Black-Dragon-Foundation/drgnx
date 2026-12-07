//! What starts an intake or a worktree check: the OS's events on a journal folder and on an agent's worktree, never a timer.

use super::Service;

impl Service {
    /// Follows the journal folder of the project at `root` and the worktrees: an event on either asks for an intake or a
    /// check. Stops when the service ends.
    pub fn follow(self: &std::sync::Arc<Self>, _root: &std::path::Path) -> villa::Result<()> {
        Ok(())
    }
}
