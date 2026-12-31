//! test-pattern: pure (D). A replay of one evening of one build machine (the desktop, 2026-12-28, 22:45 to 23:45): its jobs
//! as its job store recorded them, run through the real controller, the real room formula and the real estimate, once with
//! the rules of that evening and once with the rules of now. No real time: the model's clock is a number of ms.
//!
//! It compares two models, and it is no measure of what the machine did or will do:
//! - The hub's order and pull are a small copy of `leidangr::runners::queue::place`, not its code; the room that the hub
//!   keeps for a job that waits is its code (`forseti::room`).
//! - The disk's pressure, its limit and the time that memory takes to go to swap and back are not in it.
//! - A job grows in a line to its peak, and three of the eleven builds have the figures of another one.
//! - Until the build of 28,487 MiB ended, the builds had the warm figures, which are the same for both rules.
//! - Jobs stall for memory only beside each other. A job that is alone takes its own cold pages to swap with no stall, so the
//!   model does not show what the controller does with a job that stalls alone (it would end it).

use std::collections::BTreeMap;

use forseti::ceiling::Mode;
use forseti::control::{
    Action, Ctl, Event, Facts, KeyEstimate, Next, Pressure, Push, Running, Signal, State,
    StateFrame, Targets, admit_room, cache_margin, claim, free_for_jobs, holds_for, pause_swap_mib,
    step,
};
use forseti::estimate::{RunMode, usual_beside};
use forseti::history::{HistRow, MEM_BASIS, Reuse, RowSizing};
use forseti::model::{JobId, MachineRole, Priority};
use forseti::room::{self, Offer, Room, Seat, Waiter};
use forseti::sizing::SizingSettings;
use forseti::{Grant, Verdict};

const WINDOW_MS: u64 = 2000;
const RUNNER: &str = "desktop";
const CORES: f64 = 24.0;
/// What the machine has free for jobs with none there, and its ceiling for all its jobs, MiB.
const FREE: u64 = 28_250;
const CEILING: u64 = 29_169;
const SWAP: u64 = 73_728;
const NONE: usize = usize::MAX;

/// One job of the evening: its stage, its priority (1 to 5), whether it is heavy, when it was submitted (s; the evening
/// starts at 240), the job that it needs, its wall and CPU time (s) and its peak (MiB), then what its key's history said
/// before it: the p95 and the usual need (0: none), and the p50 and p95 of the wall time. A build's memory figures are the
/// estimate's ([`figures`]). Three builds that did not run, or not to their end, have the figures of one that did.
type Row = (
    &'static str,
    u8,
    bool,
    u64,
    usize,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
);

#[rustfmt::skip]
const EVENING: [Row; 85] = [
    ("result", 3, true, 1, NONE, 194, 87, 60, 61, 60, 85, 183),
    ("clippy", 3, true, 1, NONE, 10, 2, 209, 4201, 3463, 127, 1076),
    ("nextest", 3, true, 184, NONE, 8, 10, 129, 2393, 1668, 30, 283),
    ("fmt", 3, false, 259, NONE, 12, 8, 166, 166, 166, 30, 60),
    ("clippy", 3, true, 259, NONE, 30, 18, 453, 4201, 3463, 127, 1076),
    ("build", 3, true, 260, NONE, 16, 61, 1879, 0, 0, 73, 985),
    ("nextest", 3, true, 260, 5, 57, 75, 570, 2393, 1668, 25, 283),
    ("build", 3, true, 270, NONE, 131, 502, 9779, 0, 0, 73, 985),
    ("nextest", 3, true, 270, 7, 92, 25, 156, 2065, 956, 25, 283),
    ("fmt", 3, false, 309, NONE, 24, 10, 166, 166, 166, 30, 60),
    ("clippy", 3, true, 309, NONE, 9, 13, 1106, 4132, 2639, 68, 1076),
    ("fmt", 2, false, 418, NONE, 14, 13, 166, 166, 166, 29, 60),
    ("clippy", 2, true, 418, NONE, 1347, 1022, 3103, 4132, 2420, 66, 1067),
    ("clippy-macos", 2, true, 418, NONE, 1691, 903, 2737, 2720, 2560, 326, 686),
    ("result", 2, true, 419, NONE, 680, 1032, 5313, 5629, 5201, 235, 708),
    ("build", 2, true, 419, NONE, 1104, 2828, 28487, 0, 0, 73, 985),
    ("nextest", 2, true, 419, 15, 356, 3591, 8934, 2065, 827, 25, 283),
    ("conformance-1", 2, true, 419, 15, 262, 330, 2495, 2646, 2529, 196, 299),
    ("conformance-2", 2, true, 420, 15, 262, 353, 2577, 2702, 2603, 219, 308),
    ("conformance-3", 2, true, 421, 15, 292, 339, 2604, 2684, 2608, 191, 318),
    ("deny", 2, false, 421, NONE, 30, 5, 155, 174, 160, 3, 13),
    ("ship", 2, true, 421, NONE, 1445, 715, 2253, 2702, 2225, 337, 950),
    ("workflows", 2, false, 421, NONE, 10, 4, 88, 94, 92, 5, 29),
    ("workspaces", 2, true, 421, NONE, 1296, 554, 2203, 2656, 2190, 306, 910),
    ("xtask", 2, true, 422, NONE, 511, 265, 4270, 4243, 4095, 152, 402),
    ("result", 2, true, 423, NONE, 35, 3, 52, 258, 56, 28, 405),
    ("result", 2, true, 423, NONE, 35, 3, 52, 258, 56, 28, 405),
    ("fmt", 3, false, 469, NONE, 131, 13, 148, 166, 166, 29, 60),
    ("clippy", 3, true, 470, NONE, 118, 8, 364, 4132, 2420, 66, 1067),
    ("fmt", 3, false, 579, NONE, 64, 10, 165, 166, 166, 29, 60),
    ("clippy", 3, true, 579, NONE, 1464, 789, 2262, 4132, 2420, 66, 1067),
    ("clippy-macos", 3, true, 580, NONE, 383, 119, 2011, 2720, 2560, 326, 686),
    ("build", 3, true, 580, NONE, 44, 63, 4137, 0, 0, 73, 985),
    ("nextest", 3, true, 580, 32, 553, 3042, 7974, 2065, 827, 25, 283),
    ("conformance-1", 3, true, 581, 32, 305, 314, 2646, 2624, 2495, 177, 296),
    ("conformance-2", 3, true, 581, 32, 308, 337, 2631, 2702, 2590, 188, 304),
    ("conformance-3", 3, true, 581, 32, 326, 317, 2638, 2684, 2605, 190, 297),
    ("fsmatrix", 3, true, 581, NONE, 114, 36, 1750, 2503, 1674, 105, 214),
    ("clippy", 3, true, 724, NONE, 23, 4, 341, 3814, 2405, 66, 917),
    ("build", 3, true, 724, NONE, 30, 10, 628, 0, 0, 73, 985),
    ("nextest", 3, true, 725, 39, 48, 18, 158, 2065, 827, 25, 283),
    ("clippy", 3, true, 732, NONE, 134, 19, 1070, 3814, 2405, 66, 917),
    ("fmt", 3, false, 798, NONE, 44, 10, 164, 166, 166, 30, 131),
    ("clippy", 3, true, 799, NONE, 62, 12, 1099, 3814, 2397, 51, 917),
    ("clippy", 3, true, 960, NONE, 150, 76, 2054, 2639, 2016, 51, 254),
    ("fmt", 3, false, 987, NONE, 35, 11, 166, 166, 166, 30, 131),
    ("clippy", 3, true, 987, NONE, 59, 28, 1364, 2639, 2016, 51, 254),
    ("fmt", 3, false, 1117, NONE, 28, 10, 166, 166, 166, 32, 131),
    ("clippy", 3, true, 1117, NONE, 273, 104, 2054, 2639, 1364, 51, 254),
    ("build", 3, true, 1200, NONE, 595, 413, 4094, 0, 0, 73, 985),
    ("clippy", 3, true, 1259, NONE, 899, 446, 2261, 2639, 2016, 59, 254),
    ("build", 3, true, 1259, NONE, 985, 1671, 27653, 0, 0, 73, 985),
    ("nextest", 3, true, 1259, 51, 36, 17, 277, 7974, 827, 30, 397),
    ("clippy", 3, true, 1270, NONE, 293, 83, 1401, 2639, 2016, 59, 254),
    ("xtask-bin", 3, true, 1421, NONE, 170, 161, 1910, 4194, 4128, 157, 203),
    ("build", 3, true, 1421, NONE, 347, 1964, 14721, 0, 0, 73, 985),
    ("nextest", 3, true, 1421, 55, 84, 622, 1635, 8316, 827, 36, 533),
    ("clippy", 3, true, 1817, NONE, 259, 140, 2084, 3103, 1401, 62, 293),
    ("build", 3, true, 1942, NONE, 236, 1122, 21768, 0, 0, 73, 985),
    ("nextest", 3, true, 1942, 58, 23, 15, 141, 8316, 1635, 44, 533),
    ("build", 3, true, 2156, NONE, 347, 1964, 14721, 0, 0, 73, 985),
    ("nextest", 3, true, 2156, 60, 84, 622, 1635, 8316, 1635, 84, 84),
    ("install-bundle", 3, true, 2173, NONE, 823, 5263, 12348, 12410, 12282, 549, 1102),
    ("nextest", 3, true, 2198, NONE, 533, 3097, 8316, 7974, 827, 30, 397),
    ("install-bundle", 3, true, 2231, NONE, 823, 5309, 11962, 12410, 12282, 549, 1102),
    ("lock", 3, false, 2482, NONE, 3, 2, 126, 131, 125, 2, 5),
    ("result", 3, true, 3143, NONE, 73, 17, 427, 537, 441, 75, 186),
    ("xtask-bin", 3, true, 3225, NONE, 93, 231, 4106, 4157, 4127, 157, 191),
    ("clippy", 3, true, 3226, NONE, 62, 299, 6639, 2397, 2054, 118, 1347),
    ("install-bundle", 3, true, 3240, NONE, 8, 2, 286, 12407, 12282, 582, 1080),
    ("build", 3, true, 3273, NONE, 347, 1964, 14721, 0, 0, 73, 985),
    ("nextest", 3, true, 3273, 70, 84, 622, 1635, 8316, 1635, 84, 84),
    ("result", 3, true, 3331, NONE, 322, 513, 5608, 5629, 5313, 237, 708),
    ("fleet-update", 3, true, 3370, NONE, 130, 68, 340, 437, 378, 127, 541),
    ("xtask-bin", 3, true, 3453, NONE, 106, 235, 4126, 4157, 4127, 157, 191),
    ("result", 3, false, 3684, NONE, 13, 4, 79, 204, 198, 100, 259),
    ("result", 3, true, 3684, NONE, 80, 16, 171, 209, 199, 100, 259),
    ("result", 3, true, 3684, NONE, 80, 16, 171, 209, 199, 100, 259),
    ("result", 3, true, 3684, NONE, 425, 5027, 12529, 12489, 12173, 404, 807),
    ("result", 3, true, 3684, NONE, 336, 4068, 12054, 12096, 0, 393, 519),
    ("result", 3, true, 3684, NONE, 232, 80, 230, 204, 198, 100, 259),
    ("result", 3, true, 3684, NONE, 31, 3, 54, 53, 53, 34, 56),
    ("result", 3, true, 3684, NONE, 41, 18, 123, 129, 119, 42, 409),
    ("result", 3, true, 3684, NONE, 169, 122, 59, 61, 60, 85, 194),
    ("lock", 3, false, 3832, NONE, 3, 2, 122, 131, 125, 2, 5),
];

/// The estimate of a build in the warm mode, which the key had until its large run ended: 8109 MiB with the cache margin.
const WARM: u64 = 7085;
/// The peak of the large run: cold, it ended the warm mode.
const LARGE: u64 = 28_487;

/// The peaks of the build's cold runs before the evening, the oldest first: on the tree's size of that day, and on the size
/// before it.
const NOW: [u64; 4] = [20_005, 13_870, 127, 12_478];
const BEFORE: [u64; 11] = [
    12_357, 15_867, 770, 9_307, 13_306, 16_637, 13_226, 12_841, 9_424, 7_071, 11_581,
];

fn cold(peaks: &[u64]) -> Vec<HistRow> {
    (0..)
        .zip(peaks)
        .map(|(at, peak)| HistRow {
            key: "k".into(),
            machine: "m".into(),
            grant: Grant {
                cores: 24,
                mem_cap_mib: 0,
                reserve_mib: 0,
            },
            wall_s: 300.0,
            cpu_s: 1200.0,
            mem_peak_mib: *peak,
            verdict: Verdict::Pass,
            disturbed: false,
            at,
            in_place: false,
            disk_gib: None,
            io_mib: 0,
            sz: RowSizing {
                mem_basis: MEM_BASIS,
                reuse: Reuse::None,
                ..Default::default()
            },
        })
        .collect()
}

/// The two memory figures of a build before and after the LARGE run ended: of the evening's rule, or of the rule of NOW.
fn figures(large: bool, now: bool) -> (u64, Option<u64>) {
    if !large {
        return (WARM, None);
    }
    let peaks = [&NOW[..], &[LARGE]].concat();
    let near = cold(&BEFORE);
    let usual = usual_beside(&cold(&peaks), &[&near], RunMode::Cold, &Default::default());
    (LARGE, usual.map(|(mib, _)| mib).filter(|_| now))
}

struct Job {
    row: Row,
    id: JobId,
    est: KeyEstimate,
    started_ms: Option<u64>,
    ended_ms: Option<u64>,
    run_ms: f64,
    frozen_since: Option<u64>,
    signal: Option<Signal>,
    freezes: u32,
    cool_until: u64,
    swapped: u64,
}

impl Job {
    fn new(i: usize, row: Row) -> Job {
        let some = |v: u64| (v > 0).then_some(v);
        Job {
            row,
            id: JobId(format!("{i}-{}", row.0)),
            est: KeyEstimate {
                mem_p95_mib: some(row.8),
                mem_usual_mib: some(row.9),
                wall_p50_s: Some(row.10 as f64),
                wall_p95_s: Some(row.11 as f64),
                cpu_p50: None,
                par_peak: None,
                protected: false,
            },
            started_ms: None,
            ended_ms: None,
            run_ms: 0.0,
            frozen_since: None,
            signal: None,
            freezes: 0,
            cool_until: 0,
            swapped: 0,
        }
    }

    fn live(&self) -> bool {
        self.started_ms.is_some() && self.ended_ms.is_none()
    }

    fn prio(&self) -> Priority {
        Priority::from_number(self.row.1)
    }

    /// The cores that it keeps busy when it has them.
    fn cores(&self) -> f64 {
        (self.row.6 as f64 / self.row.5 as f64).min(CORES)
    }

    /// What it uses: a line from 0 to its peak over its wall time.
    fn grown(&self) -> u64 {
        (self.row.7 as f64 * (self.run_ms / (self.row.5 * 1000) as f64).min(1.0)) as u64
    }
}

/// What a replay did.
#[derive(Default)]
struct Told {
    pauses: u32,
    ended: u32,
    /// How many jobs were ended while one over its need, that was never paused, ran.
    unpaused: u32,
    /// Each start of a build whose estimate reads the cold runs: its need with the cache margin, and what was free, MiB.
    cold: Vec<(u64, u64)>,
    /// A line for each pause and each end: the jobs there, with what each holds, its need by the estimate and its time.
    log: Vec<String>,
    /// The core-seconds of the evening's hour that no job used.
    idle: f64,
}

struct World {
    now_ms: u64,
    rules_now: bool,
    jobs: Vec<Job>,
    ctl: Ctl,
    /// The build of the large run ended: its key's estimate reads the cold runs.
    large: bool,
    /// What the hub keeps for the runner.
    rooms: BTreeMap<String, Room>,
    out: Told,
}

impl World {
    fn new(rules_now: bool, rows: &[Row]) -> World {
        let jobs = rows.iter().enumerate().map(|(i, r)| Job::new(i, *r));
        let mut w = World {
            now_ms: 0,
            rules_now,
            jobs: jobs.collect(),
            ctl: Ctl::start(&empty()),
            large: false,
            rooms: BTreeMap::new(),
            out: Told::default(),
        };
        w.learn();
        w
    }

    /// The builds that did not start are asked with what their key's history says now.
    fn learn(&mut self) {
        let (p95, usual) = figures(self.large, self.rules_now);
        for j in &mut self.jobs {
            if j.row.0 == "build" && j.started_ms.is_none() {
                (j.est.mem_p95_mib, j.est.mem_usual_mib) = (Some(p95), usual);
            }
        }
    }

    fn facts(&self, next: Option<usize>) -> Facts {
        let live = || self.jobs.iter().filter(|j| j.live());
        let held: u64 = live().map(|j| j.grown() - j.swapped).sum();
        let swapped: u64 = live().map(|j| j.swapped).sum();
        let free = FREE.saturating_sub(held);
        let mut f = Facts {
            now_ms: self.now_ms,
            avail_mib: free,
            swap_free_mib: SWAP - swapped,
            running: live()
                .map(|j| Running {
                    job: j.id.clone(),
                    priority: j.prio(),
                    need_mib: j.grown() - j.swapped,
                    current_mib: j.grown() - j.swapped,
                    peak_mib: j.grown(),
                    est: j.est,
                    elapsed_s: j.run_ms / 1000.0,
                    acted: 0,
                    slowed: false,
                    frozen_since_ms: j.frozen_since,
                    tokens: 1,
                    freezes: j.freezes,
                    cool_until_ms: j.cool_until,
                    frozen_signal: j.frozen_since.and(j.signal),
                    swap_mib: j.swapped,
                    push: Push::Can,
                    may_swap: true,
                    test_job: j.row.0 == "nextest",
                    shares_lock: false,
                    // the runner measures each job: its memory counts for the empty machine
                    read_mib: j.grown() - j.swapped,
                    held: false,
                })
                .collect(),
            next: next.map(|i| Next {
                job: self.jobs[i].id.clone(),
                est: self.jobs[i].est,
                min_mib: 0,
            }),
            waiting: !self.waiting().is_empty(),
            ..empty()
        };
        if free < cache_margin(0) && live().filter(|j| j.frozen_since.is_none()).count() > 1 {
            // the jobs stall for memory
            f.pressure.pct.insert(Signal::MemFullWork, 40.0);
        }
        f
    }

    /// The jobs that wait, in the hub's order: by priority, then the shortest first with its wait taken off.
    fn waiting(&self) -> Vec<usize> {
        let at = |i: usize| self.jobs[i].row.3 * 1000;
        let ready = |i: &usize| {
            let j = &self.jobs[*i];
            let need = self.jobs.get(j.row.4);
            j.started_ms.is_none()
                && at(*i) <= self.now_ms
                && need.is_none_or(|n| n.ended_ms.is_some())
        };
        let mut list: Vec<usize> = (0..self.jobs.len()).filter(ready).collect();
        let key = |i: usize| {
            self.jobs[i].row.10 as f64 - (self.now_ms.saturating_sub(at(i)) as f64) / 1000.0
        };
        list.sort_by(|a, b| {
            let prio = self.jobs[*b].prio().cmp(&self.jobs[*a].prio());
            prio.then(key(*a).total_cmp(&key(*b))).then(a.cmp(b))
        });
        list
    }

    /// The controller takes E, and what it does is done.
    fn feed(&mut self, e: Event, next: Option<usize>) {
        let f = self.facts(next);
        let settings = SizingSettings::default();
        let (ctl, acts) = step(&self.ctl, &f, &e, &Targets::default(), &settings);
        let signal = match &ctl.state {
            State::Freeze {
                reason: forseti::control::Reason::Over { signal, .. },
                ..
            } => Some(*signal),
            _ => None,
        };
        self.ctl = ctl;
        let now = self.now_ms;
        for a in &acts {
            if let Action::Freeze { job, .. } | Action::Shed { job } | Action::KillPresent { job } =
                a
            {
                let what = if matches!(a, Action::Freeze { .. }) {
                    "pause"
                } else {
                    "end"
                };
                let jobs = f.running.iter().map(|r| {
                    let usual = r.est.counted_mib(pause_swap_mib(&f)).unwrap_or(0);
                    format!(
                        "{} {}/{usual} MiB {:.0} s x{}{}",
                        r.job.0,
                        r.need_mib,
                        r.elapsed_s,
                        r.freezes,
                        if r.frozen_since_ms.is_some() {
                            " paused"
                        } else {
                            ""
                        }
                    )
                });
                let jobs: Vec<String> = jobs.collect();
                let line = format!("{} s: {what} {}: {}", now / 1000, job.0, jobs.join(", "));
                self.out.log.push(line);
            }
            let of = |job: &JobId, jobs: &mut Vec<Job>, g: &dyn Fn(&mut Job)| {
                jobs.iter_mut().filter(|j| j.id == *job).for_each(g);
            };
            let push = |j: &mut Job, mib: u64| j.swapped = (j.swapped + mib).min(j.grown());
            match a {
                Action::Freeze {
                    job, reclaim_mib, ..
                } => {
                    self.out.pauses += 1;
                    of(job, &mut self.jobs, &|j| {
                        j.frozen_since = Some(now);
                        j.signal = signal;
                        j.freezes += 1;
                        push(j, *reclaim_mib);
                    });
                }
                Action::Reclaim { job, mib } => of(job, &mut self.jobs, &|j| push(j, *mib)),
                Action::Thaw { job } => of(job, &mut self.jobs, &|j| {
                    (j.frozen_since, j.swapped) = (None, 0);
                }),
                Action::Cool { job, until_ms } => {
                    of(job, &mut self.jobs, &|j| j.cool_until = *until_ms);
                }
                Action::Shed { job } | Action::KillPresent { job } => {
                    // it starts again from nothing
                    self.out.ended += 1;
                    let over = |r: &&Running| {
                        let need = r.est.counted_mib(pause_swap_mib(&f));
                        need.is_some_and(|n| r.need_mib + r.swap_mib > n + cache_margin(n))
                            && r.freezes == 0
                            && r.cool_until_ms <= now
                    };
                    if f.running.iter().any(|r| over(&r)) {
                        self.out.unpaused += 1;
                    }
                    of(job, &mut self.jobs, &|j| {
                        (j.started_ms, j.frozen_since, j.swapped) = (None, None, 0);
                        j.run_ms = 0.0;
                    });
                }
                _ => {}
            }
        }
    }

    /// The state frame that the hub has.
    fn frame(&self) -> StateFrame {
        self.ctl.sent.clone().expect("a step sends its state")
    }

    /// The runner pulls while it may, and each pull gets the first job of the order that the hub's rules let in.
    fn pulls(&mut self) {
        loop {
            let frame = self.frame();
            if !frame.takes_pulls() || self.ctl.settle_until_ms.is_some() {
                return;
            }
            let running = self.running();
            let now = match running.is_empty() {
                true => frame.clone(),
                false => frame.beside_a_job(),
            };
            let of = |i: usize| (self.jobs[i].id.clone(), self.jobs[i].prio(), i);
            let mut order: Vec<_> = self.waiting().into_iter().map(of).collect();
            room::kept_first(&self.rooms, &mut order, |job| (&job.0, job.1));
            let goes = |i: &usize| {
                let j = &self.jobs[*i];
                let ask = room::Ask {
                    job: &j.id,
                    priority: j.prio(),
                    est: &j.est,
                    min_mib: 0,
                    frame: &now,
                    free_mib: now.free_for_jobs_mib,
                    running: &running,
                    now_s: self.now_ms / 1000,
                };
                holds_for(&frame, j.prio(), &j.est, j.row.2).is_none()
                    && admit_room(&j.est, 0, &frame).is_ok()
                    && room::may_start(self.rooms.get(RUNNER), ask).is_ok()
            };
            let Some(i) = order.into_iter().map(|job| job.2).find(goes) else {
                return;
            };
            let (f, est) = (self.facts(None), self.jobs[i].est);
            if self.large && self.jobs[i].row.0 == "build" {
                let counted = est.counted_mib(pause_swap_mib(&f)).unwrap_or(0);
                let need = counted + cache_margin(counted);
                self.out.cold.push((need, f.avail_mib));
            }
            self.jobs[i].started_ms = Some(self.now_ms);
            let line = format!(
                "{} s: start {} P{}, submitted {} s",
                self.now_ms / 1000,
                self.jobs[i].id.0,
                self.jobs[i].row.1,
                self.jobs[i].row.3
            );
            self.out.log.push(line);
            let started = room::Event::Started {
                runner: RUNNER,
                job: &self.jobs[i].id,
                claim: claim(&est, 0, &frame),
            };
            self.rooms = room::step(&self.rooms, started, self.now_ms / 1000).0;
            self.feed(Event::JobWaiting, Some(i));
            self.look();
        }
    }

    /// The hub's look: which job keeps the room of the one runner, and which jobs do not fit there even alone.
    fn look(&mut self) {
        let now_s = self.now_ms / 1000;
        let waiters: Vec<Waiter> = self
            .waiting()
            .into_iter()
            .map(|i| {
                let j = &self.jobs[i];
                Waiter {
                    job: j.id.clone(),
                    priority: j.prio(),
                    offers: vec![Offer {
                        runner: RUNNER.into(),
                        est: j.est,
                        min_mib: 0,
                        disk_short: None,
                        end_s: (now_s + j.row.5) as f64,
                    }],
                }
            })
            .collect();
        let frame = self.frame();
        let asks = frame.takes_pulls() && self.ctl.settle_until_ms.is_none();
        let running = self.running();
        let seat = Seat {
            pull_mib: asks.then_some(frame.free_for_jobs_mib),
            frame,
            // no end is known here: the nights are judged by the rule without a gap
            ends: running.iter().map(|_| (None, 0)).collect(),
            running,
            in_place: false,
        };
        let seats = [(RUNNER.to_string(), seat)].into_iter().collect();
        let event = room::Event::Look {
            seats: &seats,
            waiters: &waiters,
        };
        let (rooms, changes) = room::step(&self.rooms, event, now_s);
        self.rooms = rooms;
        let lines = changes.iter().map(|c| format!("{now_s} s: {c:?}"));
        self.out.log.extend(lines);
    }

    fn running(&self) -> Vec<JobId> {
        let live = self.jobs.iter().filter(|j| j.live());
        live.map(|j| j.id.clone()).collect()
    }

    /// One pressure window.
    fn window(&mut self) {
        self.now_ms += WINDOW_MS;
        let runs = |j: &&mut Job| j.live() && j.frozen_since.is_none();
        let asked: f64 = self.jobs.iter_mut().filter(runs).map(|j| j.cores()).sum();
        let rate = (CORES / asked.max(CORES)).min(1.0);
        if (240_000..3_840_000).contains(&self.now_ms) {
            self.out.idle += (CORES - asked.min(CORES)) * WINDOW_MS as f64 / 1000.0;
        }
        let mut ended = vec![];
        for j in self.jobs.iter_mut().filter(runs) {
            j.run_ms += WINDOW_MS as f64 * rate;
            if j.run_ms >= (j.row.5 * 1000) as f64 {
                j.ended_ms = Some(self.now_ms);
                ended.push((j.id.clone(), j.row));
            }
        }
        for (id, row) in ended {
            // the one cold build of the evening: the others are rows of the warm mode
            if row.0 == "build" && row.7 == LARGE {
                self.large = true;
                self.learn();
            }
            self.feed(Event::JobEnded(id), None);
        }
        if self.ctl.settle_until_ms.is_some_and(|t| t <= self.now_ms) {
            self.feed(Event::SettleDone, None);
        }
        self.feed(Event::Window, None);
        self.look();
        self.pulls();
    }

    /// Windows until each job ended; a day of them is a hang.
    fn run(mut self) -> World {
        while self.jobs.iter().any(|j| j.ended_ms.is_none()) {
            assert!(self.now_ms < 86_400_000, "a job waits for ever");
            self.window();
        }
        self
    }

    /// The seconds that each build waited for its start.
    fn waits(&self) -> Vec<u64> {
        let builds = self.jobs.iter().filter(|j| j.row.0 == "build");
        let started = |j: &Job| j.started_ms.unwrap_or(0) / 1000;
        builds.map(|j| started(j).saturating_sub(j.row.3)).collect()
    }
}

/// A dedicated machine with no job.
fn empty() -> Facts {
    Facts {
        now_ms: 0,
        role: MachineRole::Dedicated,
        mode: Mode::Away,
        avail_mib: FREE,
        floor_mib: 0,
        ceiling_mib: CEILING,
        user_need_mib: 0,
        swap_free_mib: SWAP,
        cores: CORES as u32,
        pressure: Pressure::default(),
        running: vec![],
        next: None,
        waiting: false,
        refused: false,
        psi: true,
    }
}

/// [D] The evening with its rules and with the rules of now, by the rules that must hold; the times are only in the text of
/// a failure. A build with a cold estimate asked for more than the empty machine has, so it waited until no job was there;
/// now it asks for its usual need, which fits beside others. And with both rules no job is ended while one that is over its
/// need, and that no pause had touched, runs.
#[test]
fn the_builds_of_the_evening_no_longer_wait_for_the_whole_machine() {
    assert_eq!(
        free_for_jobs(&empty(), &SizingSettings::default()).0,
        FREE as i64
    );
    let (was, is) = (
        World::new(false, &EVENING).run(),
        World::new(true, &EVENING).run(),
    );
    let said = |w: &World| {
        let waits = w.waits();
        format!(
            "builds waited {waits:?} s, {} s in all; {} pauses, {} ended; {:.0} idle core-seconds; the last end at {} s; cold builds (need, free there): {:?}",
            waits.iter().sum::<u64>(),
            w.out.pauses,
            w.out.ended,
            w.out.idle,
            w.now_ms / 1000,
            w.out.cold
        )
    };
    let words = format!(
        "\nthen: {}\n{}\nnow:  {}\n{}",
        said(&was),
        was.out.log.join("\n"),
        said(&is),
        is.out.log.join("\n")
    );
    assert!(
        !is.out.cold.is_empty() && !was.out.cold.is_empty(),
        "{words}"
    );
    // the figures of the evening with the kept room: the last end, and the waits of the jobs of priority 2, of priority 3
    // and of those over 10 GB, from the submit to the start. They equal the figures of the approved design (2.3, row A)
    let waited = |take: &dyn Fn(&Row) -> bool| -> u64 {
        let of = is.jobs.iter().filter(|j| take(&j.row));
        of.map(|j| (j.started_ms.unwrap_or(0) / 1000).saturating_sub(j.row.3))
            .sum()
    };
    let figures = (
        is.now_ms / 1000,
        waited(&|r| r.1 == 2),
        waited(&|r| r.1 == 3),
        waited(&|r| r.1 > 1 && r.9 > 10_000),
    );
    assert_eq!(figures, (6664, 7353, 87_566, 6260), "{words}");
    assert!(was.out.cold.iter().all(|(need, _)| *need > FREE), "{words}");
    assert!(is.out.cold.iter().all(|(need, _)| *need < FREE), "{words}");
    let beside = |w: &World| w.out.cold.iter().any(|(_, free)| *free < FREE);
    assert!(!beside(&was) && beside(&is), "{words}");
    assert_eq!((was.out.unpaused, is.out.unpaused), (0, 0), "{words}");
}

/// [D] A build that grows to 28 GB, twice its usual need, beside two suites that start while it is small and grow to 9 GB,
/// more than theirs: the machine pauses jobs and pushes their memory to swap, it ends none, and each runs to its end. The
/// build holds more than its start was given at the first shortage, so it is the first one paused, between the median time
/// of its key and the longest one.
#[test]
fn a_build_that_grows_to_the_whole_machine_beside_two_others_is_paused_and_never_ended() {
    let suite = (
        "nextest", 3, true, 400, NONE, 356, 3591, 8934, 7974, 827, 25, 283,
    );
    let build = ("build", 3, true, 0, NONE, 1104, 2828, LARGE, 0, 0, 73, 985);
    let mut w = World::new(true, &[build, suite, suite]);
    w.large = true;
    w.learn();
    let w = w.run();
    let log = w.out.log.join("\n");
    let did = |l: &&String| l.contains(": pause ") || l.contains(": end ");
    let first = w.out.log.iter().find(did).map_or("", String::as_str);
    assert!(
        first.contains("pause 0-build"),
        "28 GB and 9 GB do not fit in 28 GB\n{log}"
    );
    assert_eq!((w.out.ended, w.out.unpaused), (0, 0), "{log}");
}
