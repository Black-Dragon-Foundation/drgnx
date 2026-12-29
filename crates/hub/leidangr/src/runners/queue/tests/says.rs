//! What a test runner says in its `state` frame: the values it said last, kept per queue and runner, and the frame that
//! says them. test-pattern: [D] the harness of the queue's tests (the frames are the test's own).

use super::*;

/// What a runner of this test last said in its `state` frame: the version counter and the values it carried.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Said {
    pub(super) free_mib: i64,
    pub(super) avail_mib: u64,
    pub(super) need_mib: u64,
    pub(super) stopped: bool,
    /// The controller holds for a pressure over its target.
    pub(super) over: bool,
    pub(super) disk: Option<forseti::attempt::DiskRoom>,
    pub(super) slots: Vec<String>,
    pub(super) images: Vec<String>,
    pub(super) on_battery: bool,
    /// The machine's one ceiling for a job (0: none said).
    pub(super) ceiling_mib: u64,
    /// What it would have for jobs with none of ours there.
    pub(super) when_empty: Option<forseti::control::WhenEmpty>,
}

#[derive(Default)]
pub(super) struct Says {
    /// How many times the runner started again: its epoch is one more.
    pub(super) generation: u64,
    pub(super) counter: u64,
    pub(super) said: Option<Said>,
}

thread_local! {
    pub(super) static SAYS: std::cell::RefCell<std::collections::BTreeMap<(usize, String), Says>> = Default::default();
    /// What each test runner's disk has for jobs, as its next machine read says it (none: it says nothing of its disk).
    pub(super) static DISKS: std::cell::RefCell<std::collections::BTreeMap<String, forseti::attempt::DiskRoom>> = Default::default();
}

/// Runner RUNNER's disk, from its next machine read on: FREE_MIB free and a stop floor of STOP_MIB.
pub(super) fn set_disk(runner: &str, free_mib: u64, stop_mib: u64) {
    DISKS.with(|d| {
        d.borrow_mut().insert(
            runner.to_string(),
            forseti::attempt::DiskRoom { free_mib, stop_mib },
        );
    });
}

/// What queue Q's runner RUNNER said last is kept under the queue's address (two queues of one test hold the same runner
/// name); a new `hello-ok` on the link forgets it, as a runner that starts again says everything anew.
pub(super) fn says_key(q: &Queue, runner: &str) -> (usize, String) {
    (std::ptr::from_ref(q) as usize, runner.to_string())
}

/// The `state` frame that says SAID, at VERSION, listing RUNNING.
pub(super) fn state_frame_at(
    version: forseti::attempt::Version,
    said: &Said,
    running: Vec<JobRef>,
) -> Frame {
    use forseti::control::{FreeTerms, Reason, Signal, State, StateFrame};
    Frame::State {
        version,
        frame: StateFrame {
            state: if said.over {
                State::Hold(Reason::Over {
                    signal: Signal::MemSomeSystem,
                    pct: 2.0,
                    target: 1.0,
                })
            } else if said.stopped {
                State::Hold(Reason::ModeChange)
            } else {
                State::Fill
            },
            free_for_jobs_mib: said.free_mib,
            mode: forseti::ceiling::Mode::Away,
            role: forseti::MachineRole::Dedicated,
            ceiling_mib: said.ceiling_mib,
            need_mib: said.need_mib,
            terms: FreeTerms {
                avail_mib: said.avail_mib,
                ..FreeTerms::default()
            },
            cache_margin_mib: 1024,
            backfill: None,
            above: None,
            pause_swap_mib: 0,
            when_empty: said.when_empty,
        },
        running,
        slots: said.slots.clone(),
        images: said.images.clone(),
        on_battery: said.on_battery,
        disk: said.disk,
    }
}
