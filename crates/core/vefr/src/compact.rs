//! Idle compaction: after many edits the owned chunks are many and small, and their allocations are churned. In idle
//! time the buffer rewrites them into fewer, fuller chunks, one bounded step at a time, so a pass never holds the UI
//! thread. The text never changes; a pass resumes where it stopped, even when edits came between two calls.

use std::time::Duration;

use crate::buffer::Buffer;

impl Buffer {
    /// Runs compaction steps until `budget` has passed on the clock (`stund`'s: virtual in a test), always at least
    /// one step. `Ok` when the pass reached the end of the text (the next call starts a new pass); `Elapsed` when it
    /// stopped for the budget: call again to resume.
    pub fn compact_idle(&mut self, budget: Duration) -> Result<(), stund::Elapsed> {
        let start = stund::Instant::now();
        loop {
            let at = self.compact_at.unwrap_or(0);
            match self.rope_mut().repack_step(at) {
                Some(next) => self.compact_at = Some(next),
                None => {
                    self.compact_at = None;
                    return Ok(());
                }
            }
            if start.elapsed() >= budget {
                return Err(stund::Elapsed);
            }
        }
    }
}
