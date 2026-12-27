//! The controller in `serve` (the allocator design, 5.1, 5.3): `serve` keeps one [`forseti::control::Ctl`], builds
//! [`Facts`] from one look at the machine, runs the pure [`step`] for each event and does the actions. This file owns the
//! look's PSI windows (a pressure is the growth of a `total` counter over a window of at least 2 s, never `avg10`), the
//! facts, the version of the `state` frame, and the dispatch of the actions: the frame and the settle timer here, the acts
//! on jobs in [`super::act`].

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use forseti::JobId;
use forseti::attempt::{DiskRoom, Version, epoch};
use forseti::control::{
    Action, Ctl, Event, Facts, Next as NextJob, Pressure, RoomHead, Running, Signal, StateFrame,
    Targets, WINDOW_MS, step,
};

use super::{Live, Next, Serve, now_ms};

/// The controller's clock, ms: the installed clock's monotonic time, so a window or a deadline never follows a change of
/// the wall clock (and a test's virtual clock moves it).
pub(super) fn ctl_ms() -> u64 {
    u64::try_from(stund::now().as_millis()).unwrap_or(u64::MAX)
}
use hofr::{Frame, JobRef};
use jord::linux::probe::{JobRead, PressureRead, Stall, Watch, WatchFile};

/// The file in the runner's root that keeps the epoch of its last start.
const EPOCH_FILE: &str = "state-epoch";

/// The kernel's window of a pressure trigger, µs ([`jord::linux::probe::PSI_WINDOW_US`]).
// fixed: unit — the look's window (`forseti::control::WINDOW_MS`) in µs
const WINDOW_US: f64 = (WINDOW_MS * 1000) as f64;

/// The stall of a trigger for a target of PCT percent of a window, µs (at least 1 ms).
fn stall_of_pct(pct: f64) -> u64 {
    ((pct * WINDOW_US / 100.0).round() as u64).max(1000)
}

/// The controller's cores: the work slice's cpuset WORK_CPUS when the look read it (a timing island's cores are not
/// ours: L5 of the 2026-12-21 utilization audit), else the limits' USABLE.
pub(super) fn cores_of(work_cpus: u32, usable: u32) -> u32 {
    if work_cpus > 0 { work_cpus } else { usable }
}

/// The share of a window of DT_MS ms in which a counter that rose from PREV to NOW µs stalled, percent.
pub(super) fn pct(prev: u64, now: u64, dt_ms: u64) -> f64 {
    if dt_ms == 0 {
        return 0.0;
    }
    (now.saturating_sub(prev) as f64 * 100.0 / (dt_ms as f64 * 1000.0)).min(100.0)
}

/// The triggers for TARGETS: for each signal that a file can say, the smallest hold target of the three stage sets (a
/// trigger that fires early wakes the loop once more than needed, never too late).
pub(super) fn watches(t: &Targets) -> Vec<Watch> {
    let mut least: BTreeMap<Signal, f64> = BTreeMap::new();
    for set in [&t.dedicated, &t.away, &t.present] {
        for (sig, v) in &set.hold {
            least
                .entry(*sig)
                .and_modify(|m| *m = m.min(*v))
                .or_insert(*v);
        }
    }
    least
        .into_iter()
        .filter_map(|(sig, v)| {
            let (file, kind) = match sig {
                Signal::MemSomeSystem => (WatchFile::MemorySystem, Stall::Some),
                Signal::MemFullWork => (WatchFile::WorkMemory, Stall::Full),
                Signal::MemSomeUser => (WatchFile::UserMemory, Stall::Some),
                Signal::CpuSomeUser => (WatchFile::UserCpu, Stall::Some),
                Signal::CpuSomeWork => (WatchFile::WorkCpu, Stall::Some),
                Signal::IoFullSystem => (WatchFile::IoSystem, Stall::Full),
                // the memory row's parts have no target; its trigger is the system's file above, which every stall
                // outside the work slice also moves (it may wake the loop more often, never later)
                Signal::MemSomeOtherJobs | Signal::MemSomeOutside => return None,
                // a Mac's own level: read on the beat of `ready`, no PSI trigger wakes the loop for it
                Signal::MemCritical => return None,
            };
            Some(Watch {
                file,
                kind,
                stall_us: stall_of_pct(v),
            })
        })
        .collect()
}

/// The windows of the pressure counters: the last read that is at least one window old, and the pressure it gave.
#[derive(Debug, Default)]
pub(super) struct Windows {
    base: Option<(u64, PressureRead)>,
    last: Pressure,
}

impl Windows {
    /// Whether a look at NOW_MS closes a window of a machine with no pressure file: the first one, then one each
    /// [`WINDOW_MS`].
    pub(super) fn level(&mut self, now_ms: u64) -> bool {
        let fresh = self
            .base
            .as_ref()
            .is_none_or(|(at, _)| now_ms.saturating_sub(*at) >= WINDOW_MS);
        if fresh {
            self.base = Some((now_ms, PressureRead::default()));
        }
        fresh
    }

    /// The pressure as of the read R at NOW_MS, and whether R closed a window (a window is 2 s or more: a read that comes
    /// sooner, an event of a trigger, gives the last pressure again and counts for no window).
    pub(super) fn read(&mut self, now_ms: u64, r: &PressureRead) -> (Pressure, bool) {
        let Some((at, base)) = &self.base else {
            self.base = Some((now_ms, r.clone()));
            return (self.last.clone(), false);
        };
        let dt = now_ms.saturating_sub(*at);
        if dt < WINDOW_MS {
            return (self.last.clone(), false);
        }
        let both = |f: fn(&PressureRead) -> [u64; 2]| {
            let (a, b) = (f(base), f(r));
            pct(a[0], b[0], dt).max(pct(a[1], b[1], dt))
        };
        let mut p = Pressure::default();
        p.pct.insert(
            Signal::MemSomeSystem,
            pct(base.mem_some_system_us, r.mem_some_system_us, dt),
        );
        p.pct.insert(
            Signal::MemFullWork,
            pct(base.mem_full_work_us, r.mem_full_work_us, dt),
        );
        p.pct
            .insert(Signal::MemSomeUser, both(|r| r.mem_some_user_us));
        // outside the work slice: the user session and `system.slice`, sibling files (PSI values do not add); the
        // controller's memory row reads this, never the system's file, which counts our slowed slices' stall too
        p.pct.insert(
            Signal::MemSomeOutside,
            both(|r| r.mem_some_user_us).max(pct(
                base.mem_some_system_slice_us,
                r.mem_some_system_slice_us,
                dt,
            )),
        );
        p.pct
            .insert(Signal::CpuSomeUser, both(|r| r.cpu_some_user_us));
        p.pct.insert(
            Signal::CpuSomeWork,
            pct(base.cpu_some_work_us, r.cpu_some_work_us, dt),
        );
        p.pct.insert(
            Signal::IoFullSystem,
            pct(base.io_full_system_us, r.io_full_system_us, dt),
        );
        // the read is keyed by the attempts' run ids (their slices); the controller knows a job by its id
        for (id, now) in &r.jobs {
            if let Some(was) = base.jobs.get(id) {
                let job = hofr::run_id_parts(id).map_or(id.as_str(), |(j, _)| j);
                p.per_job_mem_some.insert(
                    JobId(job.to_string()),
                    pct(was.mem_some_us, now.mem_some_us, dt),
                );
                if let (Some(was), Some(now)) = (was.io_bytes, now.io_bytes) {
                    // bytes in a millisecond are kilobytes in a second
                    let mbs = now.saturating_sub(was) as f64 / dt as f64 / 1000.0;
                    p.per_job_disk.insert(JobId(job.to_string()), mbs);
                }
            }
        }
        self.last = p.clone();
        self.base = Some((now_ms, r.clone()));
        (p, true)
    }
}

/// What the last look read, for the facts of the next event.
#[derive(Clone, Debug, Default)]
pub(super) struct Last {
    pub avail_mib: u64,
    pub ceiling_mib: u64,
    pub user_need_mib: u64,
    pub swap_free_mib: u64,
    pub pressure: Pressure,
    /// False: no pressure file was read (the controller runs on the estimates alone).
    pub psi: bool,
    /// The cores of the work slice's cpuset (L5 of the 2026-12-21 utilization audit: a timing island's cores are not
    /// ours); 0 when no file says it, and the limits' `cores_usable` stands.
    pub work_cpus: u32,
    pub jobs: BTreeMap<String, JobRead>,
    pub slots: Vec<String>,
    pub on_battery: bool,
    pub disk: Option<DiskRoom>,
}

/// What rides beside the controller's frame in the `state` frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Side {
    slots: Vec<String>,
    images: Vec<String>,
    on_battery: bool,
    disk: Option<DiskRoom>,
}

/// The controller's state in `serve`: its one writer is [`Serve::control`].
#[derive(Debug)]
pub(super) struct Link {
    /// The controller's own state; none until the first look.
    pub(super) ctl: Option<Ctl>,
    pub(super) targets: Targets,
    win: Windows,
    pub(super) last: Option<Last>,
    /// The mode the controller last saw.
    mode: Option<forseti::ceiling::Mode>,
    /// What rode beside the last frame sent.
    side: Option<Side>,
    /// The last job refused for memory or pressure, until it is admitted or withdrawn: the controller holds for it while
    /// it does not fit (the pull replaces it).
    pub(super) next: Option<NextJob>,
    version: Version,
    /// The job whose offer armed the settle (`Ctl::settle_until_ms`): if a later check refuses it, nothing started and the
    /// settle goes.
    armed_by: Option<String>,
    /// The end of the window that a state of one window holds for (a start, a change of mode): a deadline of the design.
    pub(super) window_at: Option<u64>,
    /// The jobs refused for a reason of the machine, until admitted or withdrawn.
    waits: BTreeSet<String>,
    /// Of those, the ones refused for the work disk: the disk check reads the free space for them.
    disk_waits: BTreeSet<String>,
    /// The jobs refused for a pressure: that wait ends at the look that finds the pressure under its target.
    pressure_waits: BTreeSet<String>,
    /// An offer is being judged: the `state` frame it makes goes after the offer's answer, so the hub reads the answer
    /// first and the state that follows it.
    pub(super) defer: bool,
    /// The state a deferred frame stands for (the latest), sent when the answer is out.
    owed: Option<(StateFrame, Last)>,
    /// The pull that stands at the hub, with the free-for-jobs figure it said: until a `job` answers it, or the state
    /// leaves `fill` (the hub ends it there, from the state frame). None: no pull stands.
    pulled: Option<i64>,
    /// The hub's head, for the drain rule (`job` and `no-job` carry it).
    head: Option<forseti::control::Head>,
    /// The hub's word that a job waits which this runner could take.
    waiting: bool,
    /// The hub's room head (`job-waiting`) heard before the first look, when there is no controller to take it: the
    /// event owed to the controller, delivered once at its first look and then gone (the head lives in `Ctl`).
    head_owed: Option<Option<RoomHead>>,
    /// How far the reclaims of the frozen jobs are.
    pub(super) pushes: super::push::Pushes,
    /// The attempts (by run id) whose freeze or thaw by the controller runs now. Until it ends their record does not say
    /// it, so a look in between asks for it again: that ask does nothing.
    pub(super) turning: BTreeSet<String>,
    /// What each attempt did on the disk, minute by minute, for its result. The controller never reads it.
    pub(super) disk_minutes: super::disk_minutes::DiskMinutes,
}

impl Link {
    /// A look at the machine begins.
    pub(super) fn look_begins(&mut self) {
        self.pushes.look_begins();
    }

    /// What the last look read of attempt ID (its run id).
    fn job_read(&self, id: &str) -> Option<&JobRead> {
        self.last.as_ref().and_then(|l| l.jobs.get(id))
    }

    /// What attempt ID held in memory at the last look, MiB.
    pub(super) fn held_mib(&self, id: &str) -> u64 {
        self.job_read(id).map_or(0, |j| j.current_mib)
    }

    /// What attempt ID had in swap at the last look, MiB.
    pub(super) fn swapped_mib(&self, id: &str) -> u64 {
        self.job_read(id).map_or(0, |j| j.swap_mib)
    }

    /// The link of a runner that starts at NOW_MS: its epoch is later than its last start's, kept in ROOT.
    pub(super) fn start(b: &saman::Blocking, root: &Path, now_ms: u64) -> Link {
        let file = root.join(EPOCH_FILE);
        let stored = eitri::read_string(b, Path::new(&file), eitri::SMALL_FILE)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        let e = epoch(now_ms, stored);
        if let Err(err) = eitri::replace_file(b, Path::new(&file), e.to_string().as_bytes()) {
            annall::eline!("sleipnir serve: the state's epoch: {err}");
        }
        Link {
            ctl: None,
            targets: Targets::default(),
            win: Windows::default(),
            last: None,
            mode: None,
            side: None,
            next: None,
            version: Version::first(e),
            armed_by: None,
            window_at: None,
            waits: BTreeSet::new(),
            disk_waits: BTreeSet::new(),
            pressure_waits: BTreeSet::new(),
            defer: false,
            owed: None,
            pulled: None,
            head: None,
            waiting: false,
            head_owed: None,
            pushes: super::push::Pushes::default(),
            turning: BTreeSet::new(),
            disk_minutes: Default::default(),
        }
    }

    /// The controller's jobserver token total (5.3.4); none before its first look.
    pub(super) fn tokens(&self) -> Option<u32> {
        self.ctl.as_ref().map(|c| c.tokens)
    }

    /// The end of the settle after a start of a job with no rows (a deadline the design sets: no event can say it). The
    /// controller's `Ctl` is its one store (L7 of the 2026-12-21 old-code audit); none before the first look.
    pub(super) fn settle_at(&self) -> Option<u64> {
        self.ctl.as_ref().and_then(|c| c.settle_until_ms)
    }

    /// The bounded re-read the controller armed while it acts (5.3.8): a look is due then, as no event may come first.
    /// The controller's `Ctl` is its one store.
    pub(super) fn reread_at(&self) -> Option<u64> {
        self.ctl.as_ref().and_then(|c| c.reread_at_ms)
    }

    /// The controller's last `state` frame (the one the hub heard last); none before the first look. An offer's room is
    /// judged on it ([`forseti::control::admit_room`]).
    pub(super) fn sent_frame(&self) -> Option<StateFrame> {
        self.ctl.as_ref().and_then(|c| c.sent.clone())
    }

    /// An offer waits for disk: the disk check has a reason to read the free space again.
    pub(super) fn disk_waiting(&self) -> bool {
        !self.disk_waits.is_empty()
    }

    /// JOB was refused (for the disk when DISK).
    pub(super) fn refused(&mut self, job: &str, disk: bool, pressure: bool) {
        self.waits.insert(job.to_string());
        if pressure {
            self.pressure_waits.insert(job.to_string());
        }
        if disk {
            self.disk_waits.insert(job.to_string());
        }
    }

    /// JOB is admitted, or the hub withdrew it: it waits no more. Whether it did.
    pub(super) fn released(&mut self, job: &str) -> bool {
        if self.armed_by.as_deref() == Some(job) {
            self.armed_by = None;
        }
        self.disk_waits.remove(job);
        self.pressure_waits.remove(job);
        if self.next.as_ref().is_some_and(|n| n.job.0 == job) {
            self.next = None;
        }
        self.waits.remove(job)
    }

    /// A later check refused JOB, whose offer armed the settle: nothing started, so the settle ends.
    pub(super) fn unstart(&mut self, job: &str) {
        if self.armed_by.as_deref() == Some(job) {
            self.armed_by = None;
            if let Some(c) = self.ctl.as_mut() {
                c.settle_until_ms = None;
            }
        }
    }

    /// A hello of the hub: what it wanted for an earlier link it gives again; its pull, head and waiting job were the
    /// old link's, and the new hub hears a pull again at the next state.
    pub(super) fn forget_waits(&mut self) {
        self.waits.clear();
        self.disk_waits.clear();
        self.pressure_waits.clear();
        self.next = None;
        self.pulled = None;
        self.head = None;
        self.waiting = false;
    }

    /// A look found no pressure over its hold target: what was refused for a pressure waits no more (the state that says
    /// so makes the hub offer it again).
    fn pressure_under(&mut self) {
        for j in std::mem::take(&mut self.pressure_waits) {
            self.waits.remove(&j);
            if self.next.as_ref().is_some_and(|n| n.job.0 == j) {
                self.next = None;
            }
        }
    }
}

impl<W: Write + 'static> Serve<W> {
    /// The look READ goes into the minutes of the attempts that run, for their results. Nothing here decides by them.
    fn disk_minutes_looked(&mut self, read: Option<&PressureRead>) {
        let live = &self.live;
        let minutes = &mut self.link.disk_minutes;
        minutes.keep(|id| live.values().any(|l| l.meta.r.run_id() == id));
        let Some(read) = read else {
            return;
        };
        let now = super::disk_minutes::Now {
            wall_s: now_ms() / 1000,
            ms: ctl_ms(),
            by_hand: live
                .values()
                .any(|l| !l.ended() && l.control.by_user.is_some()),
            machine_bytes: read.machine_io_bytes,
        };
        for l in live.values().filter(|l| !l.ended()) {
            let id = l.meta.r.run_id();
            if let Some(job) = read.jobs.get(&id) {
                let frozen = l.control.frozen_since_ms.is_some() || l.control.by_user.is_some();
                minutes.look(&id, &now, job, frozen);
            }
        }
    }

    /// The facts of the machine now: the last look's figures, with a row for each attempt that holds memory here (an
    /// admitted one that has not launched counts with no use: its estimate is `owed`), and NEXT, the job the hub offers.
    pub(super) fn facts(&self, last: &Last, next: Option<NextJob>) -> Facts {
        let now = ctl_ms();
        let wall = now_ms();
        let running = self
            .live
            .values()
            .filter(|l| !l.ended())
            .map(|l| {
                let started = l.meta.started();
                let read = last.jobs.get(&l.meta.r.run_id());
                Running {
                    job: JobId(l.meta.r.job.clone()),
                    priority: l.priority(),
                    need_mib: read.map_or(
                        if started.is_some() {
                            l.meta.grant.reserve_mib
                        } else {
                            0
                        },
                        |j| j.need_mib,
                    ),
                    current_mib: read.map_or(0, |j| j.current_mib),
                    peak_mib: read.map_or(0, |j| j.peak_mib),
                    // the health canary is never acted on: its end is the runner's proof; a job the controller
                    // killed is not acted on again while it ends; an act names a job and goes to its newest attempt, so
                    // an older one that still ends here is no target
                    est: forseti::estimate::KeyEstimate {
                        protected: l.meta.est.protected
                            || l.meta.spec.kind == forseti::Kind::Canary
                            || l.control.killed
                            || self
                                .live_attempt(&l.meta.r.job)
                                .is_some_and(|n| n.meta.r.attempt != l.meta.r.attempt),
                        ..l.meta.est
                    },
                    // frozen time is not run time: the rank's age leaves it out
                    elapsed_s: started.map_or(0.0, |s| {
                        let run_ms = wall
                            .saturating_sub(s * 1000)
                            .saturating_sub(l.control.frozen_total_ms(wall));
                        run_ms as f64 / 1000.0
                    }),
                    acted: l.control.acted,
                    slowed: l.control.slowed,
                    // the record's freeze is on the wall clock; the controller's clock is monotonic
                    frozen_since_ms: l
                        .control
                        .frozen_since_ms
                        .map(|s| now.saturating_sub(wall.saturating_sub(s))),
                    // a priority freeze: the record says for which head (the priority-room design, 6)
                    frozen_for: l.control.frozen_since_ms.and(l.control.for_prio),
                    tokens: 1,
                    freezes: l.control.freezes,
                    // the record's cooldown is on the wall clock too
                    cool_until_ms: match l.control.cool_until_ms {
                        0 => 0,
                        until => now + until.saturating_sub(wall),
                    },
                    // the record's, only while its freeze stands
                    frozen_signal: l.control.frozen_since_ms.and(l.control.signal),
                    swap_mib: read.map_or(0, |j| j.swap_mib),
                    push: self.link.pushes.of(&l.meta.r.run_id()),
                    // a keyed job's memory may hold a key's value: it is never written to a disk
                    may_swap: l.meta.spec.keys.is_empty(),
                    test_job: l.meta.test_job,
                    shares_lock: self.shares_lock(l),
                    held: l.control.by_user.is_some(),
                }
            })
            .collect();
        Facts {
            now_ms: now,
            role: self.limits.role,
            mode: self.presence.mode(),
            avail_mib: last.avail_mib,
            floor_mib: self.limits.floor_mib,
            ceiling_mib: last.ceiling_mib,
            user_need_mib: last.user_need_mib,
            swap_free_mib: last.swap_free_mib,
            cores: cores_of(last.work_cpus, self.limits.cores_usable),
            pressure: last.pressure.clone(),
            running,
            next,
            head: self.link.head.clone(),
            // a job waits: the hub says one does (`job-waiting`), or a job this runner refused waits for it; the
            // controller's bounded re-read is the one timer for it (5.3.8)
            waiting: self.link.waiting || !self.link.waits.is_empty(),
            psi: last.psi,
        }
    }

    /// Whether attempt L writes a cache folder that another running job writes too: a lock that L holds there can hold that
    /// job, so L is not frozen on a machine away.
    fn shares_lock(&self, l: &Live) -> bool {
        let mine = crate::sync::cache::written_in_common(&l.meta.spec);
        !mine.is_empty()
            && self
                .live
                .values()
                .filter(|o| o.meta.r != l.meta.r && !o.ended() && o.meta.started().is_some())
                .any(|o| {
                    crate::sync::cache::written_in_common(&o.meta.spec)
                        .iter()
                        .any(|c| mine.contains(c))
                })
    }

    /// Runs the controller for event E on the last look's figures, with NEXT the job offered; it commits the new state
    /// and does the actions that are done here, and returns all of them. None: no look was read yet.
    pub(super) fn ctl_step(
        &mut self,
        e: Event,
        next: Option<NextJob>,
    ) -> Option<(Vec<Action>, Next)> {
        let last = self.link.last.clone()?;
        // while a refused job waits, every look is judged for it: the controller holds until it fits
        let offered = next.is_some();
        let next = next.or_else(|| self.link.next.clone());
        let facts = self.facts(&last, next);
        let ctl = self.link.ctl.take().unwrap_or_else(|| {
            let mut c = Ctl::start(&facts);
            // a start that finds no slowed or frozen job has acted on nothing: no window of hold (a deviation from 5.3.1, which
            // holds one window after any start)
            if matches!(
                c.state,
                forseti::control::State::Hold(forseti::control::Reason::ModeChange)
            ) {
                c.state = forseti::control::State::Fill;
            }
            c
        });
        let sizing = self.control_sizing();
        let (mut ctl, acts) = step(&ctl, &facts, &e, &self.link.targets, &sizing);
        // a look that finds the refused job fitting starts nothing (the hub offers it again, and that offer's own
        // judging starts it): it arms no settle
        let acts: Vec<Action> = if offered {
            acts
        } else {
            if !matches!(
                &ctl.state,
                forseti::control::State::Hold(forseti::control::Reason::Over { .. })
            ) {
                self.link.pressure_under();
            }
            if acts.iter().any(|a| matches!(a, Action::ArmSettle { .. })) {
                ctl.settle_until_ms = None;
            }
            acts.into_iter()
                .filter(|a| !matches!(a, Action::ArmSettle { .. }))
                .collect()
        };
        // a state that holds for one window (a start, a change of mode) ends at the next window, which no event brings on an
        // idle runner: a look is due then
        self.link.window_at = match &ctl.state {
            forseti::control::State::Hold(
                forseti::control::Reason::ModeChange | forseti::control::Reason::ContentionOom,
            ) => self.link.window_at.or(Some(facts.now_ms + WINDOW_MS)),
            _ => None,
        };
        let why = super::act::FreezeWhy::of(&ctl.state);
        self.link.ctl = Some(ctl);
        let free_mib = forseti::control::free_for_jobs(&facts, &sizing).0;
        let figures = |j: &JobId| {
            let r = facts.running.iter().find(|r| r.job == *j);
            super::act::Figures {
                free_mib,
                avail_mib: facts.avail_mib,
                swap_free_mib: facts.swap_free_mib,
                need_mib: r.map_or(0, |r| r.need_mib),
                priority: r.map_or(forseti::Priority::P5, |r| r.priority),
            }
        };
        let mut out = Next::Go;
        let mut sent = false;
        // the cooldowns first: they are records only, and a thaw's own event (a step of its own) reads them back
        let cools = acts.iter().filter(|a| matches!(a, Action::Cool { .. }));
        let rest = acts.iter().filter(|a| !matches!(a, Action::Cool { .. }));
        for a in cools.chain(rest) {
            match a {
                Action::Send(frame) => {
                    sent = true;
                    if self.send_state(frame, &last) == Next::Stop {
                        out = Next::Stop;
                    }
                }
                a => self.act(a, why, figures),
            }
        }
        // the facts that ride beside the frame (the slots, the images, the battery and the disk) are the hub's too: a change
        // of one of them sends the frame again, the same version rule
        if !sent
            && self.link.side != Some(self.side(&last))
            && let Some(frame) = self.link.ctl.as_ref().and_then(|c| c.sent.clone())
            && self.send_state(&frame, &last) == Next::Stop
        {
            out = Next::Stop;
        }
        // the state frame is out: a runner in `fill` pulls (never for the step of a job that was just given)
        if !offered && out == Next::Go {
            out = self.fill_pull();
        }
        Some((acts, out))
    }

    /// The settings the controller reads: the hub's, with a light runner's reserve for its user in every mode (the limits
    /// hold it, as the laptop's rules set it).
    fn control_sizing(&self) -> forseti::SizingSettings {
        let mut s = self.sizing.clone();
        if self.limits.light_only {
            let mib = self.limits.reserve_user_mib;
            s.dedicated_reserve_mib = mib;
            s.reserve_mib = Some(mib);
            s.away_reserve_mib = mib;
        }
        s
    }

    /// What rides beside the frame in the `state` frame.
    fn side(&self, last: &Last) -> Side {
        Side {
            slots: last.slots.clone(),
            images: self.images.iter().cloned().collect(),
            on_battery: last.on_battery,
            disk: last.disk,
        }
    }

    /// The job R that the hub gave for a pull, with estimate EST: the controller steps with it as its next job, so a job with
    /// no rows arms the settle (5.3.3, rule 4). The controller never refuses it: the pull said that it could start a job
    /// now, and the controller's own signals (slow, shed, freeze) guard what comes after.
    pub(super) fn pulled_job(&mut self, r: &JobRef, est: forseti::estimate::KeyEstimate) -> Next {
        // (the hub's answer to the pull judged its `mem.min` already: the pull said it fits)
        let job = NextJob {
            job: JobId(r.job.clone()),
            est,
            min_mib: 0,
        };
        let Some((acts, sent)) = self.ctl_step(Event::JobWaiting, Some(job)) else {
            return Next::Go;
        };
        if acts.iter().any(|a| matches!(a, Action::ArmSettle { .. })) {
            self.link.armed_by = Some(r.job.clone());
        }
        sent
    }

    /// A `job` answered the pull: no pull stands now.
    pub(super) fn pull_answered(&mut self) {
        self.link.pulled = None;
    }

    /// The hub's head, from a `job` frame.
    pub(super) fn head_told(&mut self, head: Option<forseti::control::Head>) {
        self.link.head = head;
    }

    /// The hub's head, from a `no-job` frame: a change of the head runs the controller once (the drain rule reads it).
    pub(super) fn head_told_step(&mut self, head: Option<forseti::control::Head>) -> Next {
        if self.link.head == head {
            return Next::Go;
        }
        self.link.head = head;
        self.ctl_step(Event::JobWaiting, None)
            .map_or(Next::Go, |(_, n)| n)
    }

    /// The hub says whether a job waits that this runner could take (the controller reads it for the bounded re-read),
    /// and HEAD, the first waiting job of the highest priority with its need: a change of the head is the controller's
    /// `Event::Head` (the priority-room design, 4), which writes it into the controller's state. Before the first look
    /// there is no controller: the head is handed to it at that look.
    pub(super) fn job_waiting(&mut self, yes: bool, head: Option<RoomHead>) -> Next {
        let was = self.link.ctl.as_ref().map(|c| c.room_head);
        if was.is_none() {
            self.link.waiting = yes;
            self.link.head_owed = Some(head);
            return Next::Go;
        }
        if was == Some(head) {
            if self.link.waiting == yes {
                return Next::Go;
            }
            self.link.waiting = yes;
            return self
                .ctl_step(Event::JobWaiting, None)
                .map_or(Next::Go, |(_, n)| n);
        }
        self.link.waiting = yes;
        self.ctl_step(Event::Head(head), None)
            .map_or(Next::Go, |(_, n)| n)
    }

    /// The controller takes jobs (`StateFrame::takes_pulls`) and no job is in flight: the runner pulls, with the
    /// free-for-jobs figure of its state frame. One pull stands at a time; a new figure replaces it. In any other state no
    /// pull stands (the hub ends it at the state that says so).
    pub(super) fn fill_pull(&mut self) -> Next {
        if self.link.defer || !self.offers_wait.is_empty() || self.running("offer") {
            return Next::Go;
        }
        let Some(c) = self.link.ctl.as_ref() else {
            return Next::Go;
        };
        // in `fill`, draining with a backfill window, or holding for the disk's pressure (which holds no light job): the
        // frame sent says it (`takes_pulls`, the hub's rule too)
        let fill =
            c.sent.as_ref().is_some_and(StateFrame::takes_pulls) && c.settle_until_ms.is_none();
        let free = match self.free_now() {
            Some(free) if fill => free,
            _ => {
                self.link.pulled = None;
                return Next::Go;
            }
        };
        if self.link.pulled == Some(free) {
            return Next::Go;
        }
        self.link.pulled = Some(free);
        let version = self.link.version;
        self.send(&Frame::Pull {
            version,
            free_for_jobs_mib: free,
        })
    }

    /// The machine's free figure for jobs now: the one formula ([`forseti::control::free_for_jobs`], which the state
    /// frame's figure comes from too) on the last look and the attempts as they are now. An attempt admitted since that
    /// look (not launched, not read) counts its owed room, from its record: a pull never says that room is free. None: no
    /// look yet.
    fn free_now(&self) -> Option<i64> {
        let last = self.link.last.as_ref()?;
        let facts = self.facts(last, self.link.next.clone());
        Some(forseti::control::free_for_jobs(&facts, &self.control_sizing()).0)
    }

    /// The machine could not be read: no look stands, so an offer is refused, and the hub hears a state that lets nothing
    /// in (never a stale free memory).
    pub(super) fn unread(&mut self) -> Next {
        self.link.last = None;
        self.link.pulled = None;
        let frame = StateFrame {
            state: forseti::control::State::Hold(forseti::control::Reason::NoFit {
                need_mib: 0,
                free_mib: 0,
            }),
            free_for_jobs_mib: 0,
            mode: self.presence.mode(),
            role: self.limits.role,
            ceiling_mib: 0,
            need_mib: 0,
            terms: Default::default(),
            cache_margin_mib: self.sizing.cache_margin_mib,
            backfill: None,
            above: None,
            pause_swap_mib: 0,
        };
        self.send_state(&frame, &Last::default())
    }

    /// The `state` frame of FRAME, with the facts of LAST the hub reads beside it.
    fn send_state(&mut self, frame: &StateFrame, last: &Last) -> Next {
        if self.link.defer {
            self.link.owed = Some((frame.clone(), last.clone()));
            return Next::Go;
        }
        self.link.version = self.link.version.next();
        self.link.side = Some(self.side(last));
        // the hub ends the standing pull at a state that takes no pulls: this side ends it with the same frame
        if !frame.takes_pulls() {
            self.link.pulled = None;
        }
        let running: Vec<JobRef> = self
            .live
            .values()
            .filter(|l| l.meta.started().is_some())
            .map(|l| l.meta.r.clone())
            .collect();
        let images = self.images.iter().cloned().collect();
        self.send(&Frame::State {
            version: self.link.version,
            frame: frame.clone(),
            running,
            slots: last.slots.clone(),
            images,
            on_battery: last.on_battery,
            disk: last.disk,
        })
    }

    /// The offer's answer is out: the state that its judging made goes now.
    pub(super) fn flush_state(&mut self) -> Next {
        self.link.defer = false;
        match self.link.owed.take() {
            Some((frame, last)) => self.send_state(&frame, &last),
            None => Next::Go,
        }
    }

    /// The settle of a job with no rows is over (the deadline of `settle_at` passed): the controller may start the next.
    /// The deadlines are the controller's (`Ctl`): a passed one is taken off it here, so a look that is no window (which
    /// would re-arm it) never leaves it in the past.
    pub(super) fn settle_tick(&mut self) -> Next {
        if self.link.window_at.is_some_and(|at| ctl_ms() >= at) {
            self.link.window_at = None;
            self.ready_due = true;
        }
        let now = ctl_ms();
        let (mut reread, mut settle) = (false, false);
        if let Some(c) = self.link.ctl.as_mut() {
            reread = c.reread_at_ms.is_some_and(|at| now >= at);
            settle = c.settle_until_ms.is_some_and(|at| now >= at);
            if reread {
                c.reread_at_ms = None;
            }
            if settle {
                c.settle_until_ms = None;
            }
        }
        if reread {
            self.ready_due = true;
        }
        if settle {
            return self
                .ctl_step(Event::SettleDone, None)
                .map_or(Next::Go, |(_, n)| n);
        }
        Next::Go
    }

    /// One look S of the machine is in: the figures for the facts, and the controller's event for it (a window when the
    /// look closed one, else a plain read). A look with no machine says nothing: the hub's state stays as it was.
    pub(super) fn looked(
        &mut self,
        m: &forseti::MachineState,
        read: Option<PressureRead>,
        pressure_level: Option<forseti::safety::Level>,
        slots: Vec<String>,
        disk: Option<DiskRoom>,
    ) -> Next {
        let ceiling_mib = super::work::ceiling_of(&self.limits, &self.sizing, m.mem_total_mib);
        let (pressure, fresh, psi) = match &read {
            Some(r) => {
                let (p, fresh) = self.link.win.read(ctl_ms(), r);
                (p, fresh, true)
            }
            None => {
                // no pressure file (macOS): the platform's own memory-pressure level stands for memory some of the system
                let mut p = Pressure::default();
                let level_pct = match pressure_level {
                    None | Some(forseti::safety::Level::Normal) => 0.0,
                    Some(forseti::safety::Level::Tight) => 3.0,
                    Some(forseti::safety::Level::Pressure) => 6.0,
                    Some(forseti::safety::Level::Danger) => 20.0,
                };
                p.pct.insert(Signal::MemSomeSystem, level_pct);
                // critical has a rule of its own, which ends a job: nothing else frees a Mac's memory
                if pressure_level == Some(forseti::safety::Level::Danger) {
                    p.pct.insert(Signal::MemCritical, level_pct);
                }
                // a window is as long as one of a pressure file's, however many events look meanwhile
                let fresh = self.link.win.level(ctl_ms());
                (p, fresh, false)
            }
        };
        let (avail_mib, user_need_mib, swap_free_mib, jobs) = match &read {
            Some(r) => (
                r.avail_mib,
                r.user_need_mib,
                r.swap_free_mib,
                r.jobs.clone(),
            ),
            None => (m.mem_available_mib, 0, 0, BTreeMap::new()),
        };
        let here: BTreeSet<String> = self
            .live
            .values()
            .filter(|l| !l.ended())
            .map(|l| l.meta.r.run_id())
            .collect();
        self.link.pushes.keep(|id| here.contains(id));
        self.link.pushes.looked(&jobs);
        self.disk_minutes_looked(read.as_ref());
        self.link.last = Some(Last {
            avail_mib,
            ceiling_mib,
            user_need_mib,
            swap_free_mib,
            pressure,
            psi,
            work_cpus: read.as_ref().map_or(0, |r| r.work_cpus),
            jobs,
            slots,
            on_battery: !m.on_ac,
            disk,
        });
        // a disk pass that waits for a quiet disk hears the window (its pace's event)
        self.pace_looked(fresh);
        // a change of the mode (a person came or left) acts on no job: its own event; else a window or a plain read
        let mode = self.presence.mode();
        let was = self.link.mode.replace(mode);
        let moved = was.is_some_and(|was| was != mode);
        if was.is_none() {
            // the first look: the runner slice takes the weight of the mode it starts in (a person at the machine: 1)
            let w = self.link.targets.of(self.limits.role, mode).runner_weight;
            self.pool_runner_weight(w);
        }
        let e = if moved {
            Event::Presence(mode)
        } else if fresh {
            Event::Window
        } else {
            // a look inside a window moves no stage; it runs the start rule again on the new memory
            Event::JobWaiting
        };
        if self.ctl_step(e, None).map_or(Next::Go, |(_, n)| n) == Next::Stop {
            return Next::Stop;
        }
        // the room head the hub told before this first look: its event, now that the controller exists
        match self.link.head_owed.take() {
            Some(head) => self
                .ctl_step(Event::Head(head), None)
                .map_or(Next::Go, |(_, n)| n),
            None => Next::Go,
        }
    }

    /// The hub's live switches, from the next admission on: jobs may start on battery, and on a light runner the
    /// laptop-only mode ends at HEAVY_UNTIL.
    pub(super) fn rules(&mut self, battery_ok: bool, heavy_until: Option<u64>) -> Next {
        self.limits = self.limits.with_battery_ok(battery_ok);
        if self.cfg.light {
            self.limits = self.limits.with_heavy_until(heavy_until);
        }
        Next::Go
    }

    /// The hub's `machine` frame: the machine's ROLE and its resolved SIZING table (the hub sends it before its `hello` and
    /// at each change). The limits for the role, the reserves and the ceiling are read here (a few `/proc` reads, once
    /// per change) and are the new state in one step (limits, sizing, the control targets). After the hello, the pool
    /// writes the work slice's `memory.max` once and the hub is told the ceiling when it changed; before it, `hello-ok`
    /// carries the ceiling. `serve` is the one reader of the keys.
    pub(super) fn machine(
        &mut self,
        b: &saman::Blocking,
        role: forseti::MachineRole,
        sizing: forseti::SizingSettings,
    ) -> Next {
        // the hub sends the frame at each change of its settings, which may not touch this machine's keys: an equal frame
        // after the hello changes nothing
        if self.hello && role == self.limits.role && sizing == self.sizing {
            return Next::Go;
        }
        let (limits, ceiling) = match self.ctx().limits_for(b, role, &sizing) {
            Ok(l) => l,
            Err(e) => {
                annall::eline!("sleipnir serve: the machine frame is refused: {e}");
                return Next::Go;
            }
        };
        self.link.targets = sizing.control.clone().with_io_pct(limits.io_full_pct);
        self.limits = limits;
        self.sizing = sizing;
        if !self.hello || ceiling == 0 || ceiling == self.ceiling_told {
            return Next::Go;
        }
        self.ceiling_told = ceiling;
        self.pool_write(super::pool::Order::WorkMax { mib: ceiling }, |_| {});
        self.send(&hofr::Frame::Ceiling { mib: ceiling })
    }

    /// The pressure triggers to arm at the start (the watchers of the targets): none armed means the loop reads on its
    /// timer.
    pub(super) fn control_watches(&self) -> Vec<Watch> {
        watches(&self.link.targets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(mem_us: u64) -> PressureRead {
        PressureRead {
            mem_some_system_us: mem_us,
            ..PressureRead::default()
        }
    }

    // [D] a pressure is the growth of the counter over a window, so a spike between two looks shows
    #[test]
    fn a_spike_between_looks_shows_as_pressure() {
        let mut w = Windows::default();
        assert!(!w.read(10_000, &read(0)).1, "the first read is the base");
        // 100 ms of stall inside 2 s: 5 %, though the counter is flat before and after
        let (p, fresh) = w.read(12_000, &read(100_000));
        assert!(fresh);
        let v = p.pct[&Signal::MemSomeSystem];
        assert!((v - 5.0).abs() < 1e-9, "{v}");
    }

    // [D] (L5) the controller's cores are the work slice's cpuset when read: a timing island's cores are not ours
    #[test]
    fn the_cores_are_the_work_slices_cpuset() {
        assert_eq!(cores_of(20, 24), 20);
        assert_eq!(cores_of(0, 24), 24);
    }

    // [D] a read inside a window gives the last pressure and closes no window
    #[test]
    fn a_read_inside_a_window_closes_none() {
        let mut w = Windows::default();
        w.read(0, &read(0));
        let (_, fresh) = w.read(1_000, &read(900_000));
        assert!(!fresh);
    }

    // [D] the user session's pressure is the larger of its two slices: cgroup pressure does not add
    #[test]
    fn the_user_pressure_is_the_larger_slice() {
        let mut w = Windows::default();
        w.read(0, &PressureRead::default());
        let r = PressureRead {
            mem_some_user_us: [20_000, 60_000],
            ..PressureRead::default()
        };
        let (p, _) = w.read(2_000, &r);
        assert!((p.pct[&Signal::MemSomeUser] - 3.0).abs() < 1e-9);
    }

    // [D] the pressure outside the work slice is the larger of the user session's and `system.slice`'s, never the
    // system's file: the system's file counts our own slowed slices' stall (the c41 fault, the design 5.3.2)
    #[test]
    fn the_outside_pressure_never_reads_the_system_file() {
        let mut w = Windows::default();
        w.read(0, &PressureRead::default());
        let r = PressureRead {
            mem_some_system_us: 1_620_000,
            mem_some_user_us: [20_000, 0],
            mem_some_system_slice_us: 40_000,
            ..PressureRead::default()
        };
        let (p, _) = w.read(2_000, &r);
        assert!((p.pct[&Signal::MemSomeSystem] - 81.0).abs() < 1e-9);
        let v = p.pct[&Signal::MemSomeOutside];
        assert!((v - 2.0).abs() < 1e-9, "{v}");
    }

    // [D] a job's disk work is the growth of its counter over the window, MB/s; a job with no counter, or that was not there
    // at the window's start, has none
    #[test]
    fn a_jobs_disk_work_is_the_growth_of_its_counter() {
        use jord::linux::probe::JobRead;
        let read = |jobs: &[(&str, Option<u64>)]| PressureRead {
            jobs: jobs
                .iter()
                .map(|(id, io_bytes)| {
                    let read = JobRead {
                        io_bytes: *io_bytes,
                        ..JobRead::default()
                    };
                    (id.to_string(), read)
                })
                .collect(),
            ..PressureRead::default()
        };
        let mut w = Windows::default();
        w.read(
            0,
            &read(&[("a_1", Some(1_000_000)), ("b_1", Some(5)), ("c_1", None)]),
        );
        let (p, _) = w.read(
            4_000,
            &read(&[
                ("a_1", Some(721_000_000)),
                ("b_1", Some(5)),
                ("c_1", None),
                ("d_1", Some(9)),
            ]),
        );
        let want = [("a", 180.0), ("b", 0.0)];
        assert_eq!(
            p.per_job_disk,
            want.map(|(j, mbs)| (JobId(j.into()), mbs)).into()
        );
    }

    // [D] a restarted runner's first state is newer than its last, whatever its clock says
    #[test]
    fn a_restarted_runners_first_state_is_newer_than_its_last() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let first = Link::start(b, d.path(), 5_000);
            // the clock went back: the stored epoch still wins
            let again = Link::start(b, d.path(), 1_000);
            assert!(again.version.next() > first.version.next());
        })
        .unwrap();
    }

    // [D] a trigger is as early as the smallest hold target
    #[test]
    fn the_triggers_follow_the_smallest_hold_target() {
        let w = watches(&Targets::default());
        let user = w.iter().find(|w| w.file == WatchFile::UserMemory).unwrap();
        // 0.1 % of 2 s
        assert_eq!(user.stall_us, 2_000);
    }

    // [D] tmpfs root, the clock held (R14 of the control-loops inventory): the link's lost bound is the machine frame's
    // `jobs.sizing.link.lost-s`, the same key the hub reads; before the frame it is the default of both sides
    #[test]
    fn the_link_is_lost_after_the_machine_frames_bound() {
        saman::entry(|b| {
            let clock = stund::Manual::default();
            let _on = clock.on_this_thread();
            let d = tempfile::tempdir().unwrap();
            let cfg = crate::serve::Config {
                root: d.path().join("root"),
                prefix: "t".into(),
                hub_id: "hubA".into(),
                name: "fake".into(),
                watchdog: None,
                allow: Default::default(),
                io_pct: None,
                island: None,
                features: vec![],
                exe: None,
                light: false,
            };
            let fake = super::super::platform::fake::Fake::new(d.path().join("run"));
            let mut s = Serve::with_platform(b, cfg, std::io::sink(), Box::new(fake)).unwrap();
            let mut sizing = forseti::SizingSettings::default();
            sizing.link = forseti::sizing::Link {
                ping_s: 1,
                lost_s: 2,
            };
            let role = s.limits.role;
            assert!(s.machine(b, role, sizing) == Next::Go);
            s.last_frame = stund::Instant::now();
            clock.advance(std::time::Duration::from_secs(3));
            assert!(
                s.tick(b) == Next::Stop,
                "3 s without a frame, past a bound of 2 s"
            );
        })
        .unwrap();
    }
}
