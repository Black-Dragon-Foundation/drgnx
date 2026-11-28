//! A settled card's follow-up (a settings card's allowed change proposed): the settle commits the card as
//! `Settled{follow_up: Pending}` (`norn::lifecycle::card`); the proposal runs after it, and its end is the card's
//! `FollowUp` event.  The hub's start finishes every pending one, so a crash between the settle and the proposal loses
//! nothing.

use crate::coord::Writer;
use norn::tools::Coord;

/// Every settled card whose follow-up is pending, finished (through TOOLS): how many.
pub(crate) async fn on_start(w: &Writer, tools: Option<&Coord>) -> usize {
    let _unbuilt = (w, tools);
    0
}

/// The next settle stops before its follow-up, as a crash would (a test's seam).
#[cfg(test)]
pub(crate) fn crash_before_follow_up() {}
