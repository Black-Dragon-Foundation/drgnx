//! Whether the loop of `serve` rests (docs/develop/sleipnir.md, "Rest"): no attempt is live or ends here, no blocking call and
//! no cleanup runs, and no removal, look or disk event is owed. What a job's end sets off goes on after its record is
//! closed (the scratch goes, the register reads the folder's size again), so the record does not say it. A test that
//! needs a runner that writes nothing more asks the loop. Test builds and the `fake-platform` feature only.

use super::{Event, Serve};
use std::io::Write;
use std::sync::mpsc;

/// What runs on the loop, once, when it rests.
pub(super) type Said = Box<dyn FnOnce() + Send>;

/// The way to ask the loop of a running `serve` ([`super::run_asked`]).
pub struct RestAsk(pub(super) mpsc::Sender<Event>);

impl RestAsk {
    /// SAID runs at the end of the loop's first turn from now on in which it rests: every frame and every call's end that
    /// the loop had before this question is behind it. SAID is dropped when `serve` ends first. False: it ended already.
    pub fn ask(&self, said: impl FnOnce() + Send + 'static) -> bool {
        self.0.send(Event::Rest(Box::new(said))).is_ok()
    }
}

impl<W: Write + 'static> Serve<W> {
    /// Nothing here runs or is owed that writes a file of the runner.
    pub(super) fn at_rest(&self) -> bool {
        self.hello
            && self.live.is_empty()
            && self.ending.is_empty()
            && self.calls.count() == 0
            && !self.cleaning
            && self.scratch_owed.is_empty()
            && !self.look_due
            && self.look_again.is_none()
            && !self.disk.event_owed
            && self.disk.pending.is_empty()
            && !self.disk.pass.running()
    }

    /// The end of a turn of the loop: who asked hears it when the loop rests.
    pub(super) fn tell_rest(&mut self) {
        if !self.rest_asks.is_empty() && self.at_rest() {
            for said in std::mem::take(&mut self.rest_asks) {
                said();
            }
        }
    }
}
