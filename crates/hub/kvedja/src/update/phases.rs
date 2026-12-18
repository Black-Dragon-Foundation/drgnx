//! The phase times of one update: a row ([`forseti::phase_row::PhaseRow`]) for each step that takes time (the bundle
//! check, the store keep, the hub's stop and start, each runner's copy and canary). The rows go to the `--json` report
//! and to the log; the update's host never reads a clock but through [`stund::Lap`].

use std::cell::RefCell;

use forseti::phase_row::PhaseRow;

/// The rows of one update, in the order the steps ran.
#[derive(Default)]
pub struct Phases(RefCell<Vec<PhaseRow>>);

impl Phases {
    /// Runs F and keeps a row named NAME for it.
    pub fn time<T>(&self, name: &str, f: impl FnOnce() -> T) -> T {
        let lap = stund::Lap::start();
        let out = f();
        self.0.borrow_mut().push(PhaseRow {
            phase: name.into(),
            start: lap.start_s(),
            secs: lap.secs(),
        });
        out
    }

    /// The rows kept so far.
    pub fn rows(&self) -> Vec<PhaseRow> {
        self.0.borrow().clone()
    }
}
