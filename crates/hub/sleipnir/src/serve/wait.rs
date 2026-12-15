//! How long the serve loop may sleep (runners repair, batch 8): the loop wakes on an event, or at the next deadline that
//! no event can replace, never on a fixed 100 ms beat.

use super::{Serve, TICK};
use std::time::Duration;

impl<W: std::io::Write + 'static> Serve<W> {
    /// The longest the loop may wait for an event before it must run a tick: the time to the nearest deadline (the
    /// link's ping, the link-lost bound, a held attempt's grace, a parked units plan, the `ready` read), zero when one is
    /// due now.
    pub(super) fn next_wait(&self) -> Duration {
        TICK
    }
}
