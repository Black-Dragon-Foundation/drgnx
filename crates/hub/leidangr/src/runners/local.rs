//! This machine (docs/develop/hub.md, "Runners: the queue"; the allocator design, step 8): the hub runs no admission of
//! its own. This machine's one admitter is its own `serve` (`runners::here`), as on every runner.
//!
//! - **A job that acts in place** (a session's, a sealed, a keyed, a progress-watched one, a server): it starts in the
//!   hub's process tree, but only on the standing pull of this machine's `serve`, judged by
//!   [`forseti::control::admit_room`] on that `serve`'s last `state` frame ([`in_place`]): the one room formula that its
//!   admission and its controller read, so the hub and the machine never disagree (the manager's call, 2026-12-20). The
//!   move of these jobs into `serve`'s job-exec is split step P1 (the allocator design, "Gaps").
//! - **By count** ([`Admission::Fixed`]): tests and the conformance lane admit in-place jobs by a count, never by the
//!   machine they happen to run on ([`by_count`]).
//!
//! The laptop is a light machine: a heavy job is never placed here unless the laptop-only mode is on
//! ([`LocalRunner::light_only_at`]). Its disk has one guard, its own `serve`'s, as on every runner (audit D10): the hub
//! keeps no register over its job folder. An in-place job's folder goes with its job's end (the job layer's), and the
//! guard counts the folder's bytes as others' until the split step P1 moves these jobs into `serve`.

use forseti::control::StateFrame;
use forseti::estimate::KeyEstimate;
use forseti::{Grant, JobSpec, WaitReason};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The slots of a hub that admits by count.
pub const FIXED_SLOTS: u32 = 4;

/// How this machine admits the jobs that act in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// On the standing pull and the last `state` frame of this machine's own `serve` ([`in_place`]).
    Live,
    /// By count: at most this many jobs at once (tests and the conformance lane, [`by_count`]).
    Fixed(u32),
}

impl Default for Admission {
    /// On this machine's `serve`, on every platform.
    fn default() -> Admission {
        Admission::Live
    }
}

/// The refusal of a job whose least memory, NEED_MIB, is over a machine's one ceiling for a job, CEILING_MIB (none or
/// 0: none said): it never fits there, whatever is free (R-G 2 part 2). The hub's placement and this machine's in-place
/// admission read this one rule.
pub fn below_floor(need_mib: u64, ceiling_mib: Option<u64>) -> Option<WaitReason> {
    let ceiling_mib = ceiling_mib.filter(|c| *c > 0)?;
    (need_mib > ceiling_mib).then_some(WaitReason::BelowFloor {
        need_mib,
        ceiling_mib,
    })
}

/// Whether in-place job JOB of effective priority PRIO (its spec SPEC), with estimate EST, may start on this machine now:
/// this machine's `serve` said FRAME last, and PULLING says whether its pull stands. Its controller must be in `fill`, or drain for JOB itself
/// ([`forseti::control::State::holds`]: a job is never held by its own reservation); the room is the one formula
/// ([`forseti::control::admit_room`]) on FRAME, so this admission and the frame never disagree; and the job answers the
/// pull, as a runner's job does. The grant: the cores of its learned parallelism up to the MACHINE_CORES, a cap of the
/// job's own maximum under the machine's ceiling (which `serve` computes with the machine's `max-job-mib` key), and the
/// memory its estimate counts.
pub fn in_place(
    (job, prio): (&forseti::JobId, forseti::Priority),
    spec: &JobSpec,
    est: &KeyEstimate,
    frame: &StateFrame,
    pulling: bool,
    machine_cores: u32,
) -> Result<Grant, WaitReason> {
    if let Some(reason) = forseti::control::holds_for(frame, job, prio, est, spec.heavy()) {
        return Err(reason.wait_reason(frame.mode));
    }
    let min = spec.mem_mib.min;
    if let Some(why) = below_floor(min, Some(frame.ceiling_mib)) {
        return Err(why);
    }
    forseti::control::admit_room(est, min, frame)?;
    if !pulling {
        // it fits, but this machine's serve has not asked: it waits for the pull, never for memory
        return Err(WaitReason::NoPull);
    }
    let guard = forseti::ceiling::hard(
        spec.mem_mib.max,
        (frame.ceiling_mib > 0).then_some(frame.ceiling_mib),
    );
    let est_mib = forseti::grant::reserve_mib(est, min, frame.pause_swap_mib);
    Ok(forseti::grant::grant_for(spec, est_mib, guard, machine_cores).0)
}

/// Whether in-place job SPEC may start by count: RUNNING of at most SLOTS run here. The grant: the job's least cores and
/// its memory range.
pub fn by_count(spec: &JobSpec, running: usize, slots: u32) -> Result<Grant, WaitReason> {
    if running >= slots as usize {
        return Err(WaitReason::Threads);
    }
    let cap = forseti::ceiling::hard(spec.mem_mib.max, None);
    Ok(Grant {
        cores: spec.cores.min,
        mem_cap_mib: cap,
        reserve_mib: spec.mem_mib.min.min(cap),
    })
}

/// The hub's own machine.
pub struct LocalRunner {
    admission: Admission,
    /// The slot count reads it.
    #[cfg(target_os = "linux")]
    probe: Option<jord::linux::probe::Probe>,
    /// The reader of the `jobs.sizing` table, read at every use (never kept): this machine's reserve for the user is the
    /// keys of the machine `local`.
    sizing_read: std::sync::Mutex<Option<super::queue::SizingRead>>,
    /// The user's live switches here, read at every placement so a change reaches the jobs already waiting:
    /// `battery_ok` and the laptop-only mode's end (0: none). `jobs_on` is false while the user paused this machine
    /// (`runner pause local`, `runner switch --jobs off`). All three are a copy of this
    /// machine's registry record (the one store): `registry::seed_local` gives them before the queue opens, and the
    /// registry's writes reach them through the queue's turn. This machine's `serve` hears them as `rules` frames.
    battery_ok: AtomicBool,
    jobs_on: AtomicBool,
    heavy_until: AtomicU64,
    /// The jobs that started here on battery because `battery_ok` allowed it.
    battery_runs: std::sync::Mutex<std::collections::BTreeSet<String>>,
    /// The other runner that has this account now ([`LocalRunner::set_account_taken`]).
    account_taken: std::sync::Mutex<Option<String>>,
    /// Told when the user asks for this machine's runner while it is refused ([`LocalRunner::ask_again`]).
    asked: std::sync::Arc<tokio::sync::Notify>,
}

impl LocalRunner {
    /// Job ID started here on battery, because `battery_ok` allowed it: its record and `jobs why` say so
    /// ([`LocalRunner::ran_on_battery`]).
    pub fn note_battery_run(&self, id: &str) {
        saman::lock(&self.battery_runs).insert(id.to_string());
    }

    /// The `jobs.sizing` reader: this machine's reserve for the user is read from it at every use.
    pub fn read_sizing(&self, read: super::queue::SizingRead) {
        *saman::lock(&self.sizing_read) = Some(read);
    }

    /// MACHINE's `jobs.sizing` as the reader says now (none: the defaults; a table that does not decode: the defaults,
    /// with a warning). The queue's handle reads it here, outside the owner: an ask's bound, a new link's timers.
    pub fn sizing_of(&self, machine: &str) -> forseti::SizingSettings {
        let Some(read) = saman::lock(&self.sizing_read).clone() else {
            return forseti::SizingSettings::default();
        };
        let user = read();
        match super::sizing_table::resolve(&user, None, machine) {
            Ok((s, _)) => s,
            Err(e) => {
                tracing::warn!(machine, error = %e, "jobs.sizing does not decode: the defaults");
                forseti::SizingSettings::default()
            }
        }
    }

    /// The job store's bounds (`jobs.sizing.store`, as the machine `local` has them), read at every use: how long an
    /// ask waits for the ack of its batch.
    pub fn store_bounds(&self) -> forseti::sizing::StoreBounds {
        self.sizing_of(super::queue::LOCAL).store
    }

    /// Whether only light jobs are placed here at NOW: always, but while the laptop-only mode is on.
    pub fn light_only_at(&self, now: u64) -> bool {
        !self.heavy_mode_at(now)
    }

    /// Whether job ID started here on battery under `battery_ok`.
    pub fn ran_on_battery(&self, id: &str) -> bool {
        saman::lock(&self.battery_runs).contains(id)
    }

    /// `battery_ok` set or cleared: from the next try on, jobs may start on battery (their runs are flagged).
    pub fn set_battery_ok(&self, ok: bool) {
        self.battery_ok.store(ok, Ordering::Relaxed);
    }

    /// This machine takes jobs (ON), or the user switched that off: from the next try on, every job is refused here.
    pub fn set_jobs_on(&self, on: bool) {
        self.jobs_on.store(on, Ordering::Relaxed);
    }

    /// Whether this machine takes jobs ([`LocalRunner::set_jobs_on`]).
    pub fn jobs_on(&self) -> bool {
        self.jobs_on.load(Ordering::Relaxed)
    }

    /// Why the user's switch keeps jobs off this machine, as the typed state `status` and `doctor` show; none while it
    /// takes jobs.
    pub fn jobs_off(&self) -> Option<runstav::methods::hub::Degraded> {
        (!self.jobs_on()).then(|| runstav::methods::hub::Degraded {
            part: "runners/local".to_string(),
            kind: "jobs-off".to_string(),
            why: "paused by user: this machine takes no job (`drgnx runner resume local` ends it)"
                .to_string(),
        })
    }

    /// Another runner has this machine's account (WHO: its folder, its hub, its process), so this hub's own runner does not
    /// start; none: it may start. The queue's owner writes it with the fact of the runner's link, whose copy it is: `status`
    /// reads it while the owner is busy.
    pub(in crate::runners) fn set_account_taken(&self, who: Option<String>) {
        *saman::lock(&self.account_taken) = who;
    }

    /// The user asks for this machine's runner (`runner resume local`): one that was refused is started again.
    pub(in crate::runners) fn ask_again(&self) {
        // with no refusal nobody waits: a word that is kept would start a later refused one by itself
        if saman::lock(&self.account_taken).is_some() {
            self.asked.notify_one();
        }
    }

    /// What [`LocalRunner::ask_again`] tells.
    pub(in crate::runners) fn asked(&self) -> std::sync::Arc<tokio::sync::Notify> {
        self.asked.clone()
    }

    /// Why this hub's own runner is off while another runner has the account, with what to do, as the typed state that
    /// `status`, `doctor`, `jobs` and the runner list show; none while it is not so.
    pub fn account_taken(&self) -> Option<runstav::methods::hub::Degraded> {
        let who = saman::lock(&self.account_taken).clone()?;
        Some(runstav::methods::hub::Degraded {
            part: "runners/local".to_string(),
            kind: "account-taken".to_string(),
            why: sleipnir::serve::account::taken_text(super::queue::LOCAL, &who),
        })
    }

    /// The laptop-only mode until UNTIL (unix seconds), none to end it now.
    pub fn set_heavy_until(&self, until: Option<u64>) {
        self.heavy_until
            .store(until.unwrap_or(0), Ordering::Relaxed);
    }

    /// The switches as set: `battery_ok` and the laptop-only mode's end.
    pub fn switches(&self) -> (bool, Option<u64>) {
        let until = self.heavy_until.load(Ordering::Relaxed);
        (
            self.battery_ok.load(Ordering::Relaxed),
            (until > 0).then_some(until),
        )
    }

    /// Whether the laptop-only mode is on at NOW (every heavy run it allows says so).
    pub fn heavy_mode_at(&self, now: u64) -> bool {
        self.heavy_until.load(Ordering::Relaxed) > now
    }

    /// This machine, admitting in-place jobs by ADMISSION; its probe reads for FOLDER (the hub's job folder).
    pub fn new(b: &saman::Blocking, admission: Admission, folder: &Path) -> LocalRunner {
        #[cfg(target_os = "linux")]
        let probe = match admission {
            Admission::Live => {
                match jord::linux::probe::Probe::system(b, "local", "drgnx-hub", folder) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        tracing::warn!("runners: this machine's probe (its slot count): {e}");
                        None
                    }
                }
            }
            Admission::Fixed(_) => None,
        };
        #[cfg(not(target_os = "linux"))]
        let _only_when_used_elsewhere = (b, folder);
        LocalRunner {
            admission,
            #[cfg(target_os = "linux")]
            probe,
            sizing_read: std::sync::Mutex::new(None),
            battery_ok: AtomicBool::new(true),
            jobs_on: AtomicBool::new(true),
            heavy_until: AtomicU64::new(0),
            battery_runs: Default::default(),
            account_taken: Default::default(),
            asked: Default::default(),
        }
    }

    pub fn admission(&self) -> Admission {
        self.admission
    }

    /// How many jobs this machine takes at once, as the machines list shows it: the count, or live the CPUs usable less
    /// the threads the user keeps (`jobs.sizing` of the machine `local`); the fixed count when the probe can't say.
    pub fn slots(&self, b: &saman::Blocking) -> usize {
        if let Admission::Fixed(n) = self.admission {
            return n as usize;
        }
        #[cfg(target_os = "linux")]
        if let Some(Ok(cpus)) = self.probe.as_ref().map(|p| p.cpus_usable(b)) {
            let read = saman::lock(&self.sizing_read).clone();
            let (_, threads) = super::here::reserve_of(read.as_ref());
            return cpus
                .len()
                .saturating_sub(threads.unwrap_or(0) as usize)
                .max(1);
        }
        let _only_when_used_elsewhere = &b;
        FIXED_SLOTS as usize
    }
}

/// What a job here uses, in MiB: its SLICE's non-reclaimable memory (`anon + kernel + shmem`, never the page cache: the
/// one definition, [`jord::linux::probe::CgroupStat::need_bytes`]), under the user manager's cgroup MANAGER; none
/// when the slice can't be read (design §0.3 R2).
#[cfg(target_os = "linux")]
pub fn slice_used_mib(b: &saman::Blocking, manager: &Path, slice: &str) -> Option<u64> {
    let dir = manager.join(jord::linux::probe::slice_path(slice));
    let s = jord::linux::probe::CgroupStat::read(b, &dir).ok()?;
    Some(s.need_mib())
}

/// The reader of the hub's own jobs' use the queue counts ([`crate::runners::queue::Queue::read_local_use`]): each
/// job's slice under this process's user manager.
#[cfg(target_os = "linux")]
pub fn local_use(b: &saman::Blocking) -> crate::runners::queue::LocalUse {
    let manager = own_manager(b);
    Box::new(move |b, id| slice_used_mib(b, &manager, &crate::exec::unit::job_slice_name(id)))
}

/// The cgroup folder of this process's user manager.
#[cfg(target_os = "linux")]
fn own_manager(b: &saman::Blocking) -> std::path::PathBuf {
    let uid = rustix::process::getuid().as_raw();
    let own = eitri::fs::read_to_string(b, "/proc/self/cgroup").unwrap_or_default();
    Path::new("/sys/fs/cgroup").join(jord::linux::probe::manager_cgroup(&own, uid))
}

/// The cgroup folder of local job ID's slice (`drgnx-job-<id>.slice`) under this process's user manager.
#[cfg(target_os = "linux")]
pub fn job_slice_dir(b: &saman::Blocking, id: &str) -> std::path::PathBuf {
    own_manager(b).join(jord::linux::probe::slice_path(
        &crate::exec::unit::job_slice_name(id),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::queue::blank_spec;
    use forseti::MachineRole;
    use forseti::ceiling::Mode;
    use forseti::control::{FreeTerms, Reason, State};
    use proptest::prelude::*;

    // [D] pure: by count, the machines list shows the count
    #[test]
    fn the_local_runner_shows_its_slots() {
        saman::entry(|b| {
            assert_eq!(
                LocalRunner::new(b, Admission::Fixed(3), Path::new("/")).slots(b),
                3
            );
        })
        .unwrap();
    }

    // [D] pure (R12 and R14 of the control-loops inventory): an ask's wait is `jobs.sizing.store.ask-bound-s` as the
    // machine `local` has it, and a new link's timers are its machine's `jobs.sizing.link`, read at each use; with no
    // reader, the defaults
    #[test]
    fn the_ask_bound_and_the_link_timers_are_the_machines_settings() {
        saman::entry(|b| {
            let r = LocalRunner::new(b, Admission::Fixed(1), Path::new("/"));
            assert_eq!(r.store_bounds(), forseti::sizing::StoreBounds::default());
            r.read_sizing(std::sync::Arc::new(|| {
                serde_json::json!({
                    "store": {"ask-bound-s": 3},
                    "machine": {
                        "local": {"store": {"depth-max": 9}},
                        "desk": {"link": {"ping-s": 4, "lost-s": 20}},
                    },
                })
            }));
            let s = r.store_bounds();
            assert_eq!((s.ask_bound_s, s.depth_max), (3, 9));
            let desk = r.sizing_of("desk").link;
            assert_eq!((desk.ping_s, desk.lost_s), (4, 20));
            assert_eq!(r.sizing_of("other").link, forseti::sizing::Link::default());
        })
        .unwrap();
    }

    // [D] pure: by count, a job waits for a free slot, and its grant is its own memory range
    #[test]
    fn the_count_admits_up_to_its_slots_under_the_ceiling() {
        let mut spec = blank_spec("x1");
        spec.mem_mib = forseti::Range {
            min: 4096,
            max: 8192,
        };
        assert!(by_count(&spec, 1, 2).is_ok());
        assert_eq!(by_count(&spec, 2, 2), Err(WaitReason::Threads));
        assert_eq!(by_count(&spec, 0, 0), Err(WaitReason::Threads));
        let g = by_count(&spec, 0, 2).unwrap();
        assert_eq!((g.mem_cap_mib, g.reserve_mib), (8192, 4096));
    }

    /// A state frame in `fill` with FREE MiB free for jobs, a ceiling of CEILING (0: none), NEED of running jobs and
    /// OWED of young ones.
    fn frame(free: i64, ceiling: u64, need: u64, owed: u64) -> StateFrame {
        StateFrame {
            state: State::Fill,
            free_for_jobs_mib: free,
            mode: Mode::Away,
            role: MachineRole::Shared,
            ceiling_mib: ceiling,
            need_mib: need,
            terms: FreeTerms {
                owed_mib: owed,
                ..Default::default()
            },
            cache_margin_mib: 1024,
            backfill: None,
            above: None,
            pause_swap_mib: 0,
            when_empty: None,
        }
    }

    fn est(p95: Option<u64>) -> KeyEstimate {
        KeyEstimate {
            mem_p95_mib: p95,
            ..KeyEstimate::default()
        }
    }

    /// [`super::in_place`] for a job of the usual priority.
    fn in_place(
        job: &forseti::JobId,
        spec: &JobSpec,
        est: &KeyEstimate,
        frame: &StateFrame,
        pulling: bool,
        cores: u32,
    ) -> Result<Grant, WaitReason> {
        super::in_place(
            (job, forseti::Priority::P3),
            spec,
            est,
            frame,
            pulling,
            cores,
        )
    }

    // [D] pure (the design of 2026-12-24): beside a job paused for memory only a job of a higher priority starts in
    // place; one of the same priority waits for the paused job, and says so
    #[test]
    fn beside_a_paused_job_only_a_more_important_one_starts_in_place() {
        use forseti::Priority;
        let mut spec = blank_spec("x1");
        spec.mem_mib = forseti::Range {
            min: 1024,
            max: 8192,
        };
        let x1 = forseti::JobId("x1".into());
        let paused = forseti::JobId("p".into());
        let mut fr = frame(20_000, 0, 0, 0);
        fr.state = State::Freeze {
            reason: Reason::PausedFirst {
                job: paused.clone(),
            },
            job: paused.clone(),
            windows: 0,
        };
        fr.above = Some(Priority::P3);
        let start = |prio| super::in_place((&x1, prio), &spec, &est(Some(2000)), &fr, true, 64);
        assert!(start(Priority::P2).is_ok());
        assert_eq!(
            start(Priority::P3),
            Err(WaitReason::PausedFirst(paused.clone()))
        );
        assert_eq!(start(Priority::P4), Err(WaitReason::PausedFirst(paused)));
    }

    // [D] pure (the manager's call, 2026-12-20: one admission path): an in-place job starts only on the standing pull of
    // this machine's serve, in `fill`, when the frame's room covers it; a hold names its reason
    #[test]
    fn an_in_place_job_starts_only_on_the_serves_pull_and_room() {
        let mut spec = blank_spec("x1");
        spec.mem_mib = forseti::Range {
            min: 1024,
            max: 8192,
        };
        let e = est(Some(2000));
        let x1 = forseti::JobId("x1".into());
        let roomy = frame(20_000, 0, 0, 0);
        let g = in_place(&x1, &spec, &e, &roomy, true, 64).expect("room and a pull");
        assert_eq!(g.reserve_mib, 2000);
        // it fits, and no pull stands: the wait names the missing pull, never a lack of memory (c45 item c: `jobs why`
        // said "needs 512 MiB; 18969 MiB is free")
        assert_eq!(
            in_place(&x1, &spec, &e, &roomy, false, 64),
            Err(WaitReason::NoPull),
            "no pull stands"
        );
        assert!(matches!(
            in_place(&x1, &spec, &e, &frame(2500, 0, 0, 0), true, 64),
            Err(WaitReason::NoRoom { .. })
        ));
        let mut held = roomy.clone();
        held.state = State::Hold(Reason::Settle);
        assert_eq!(
            in_place(&x1, &spec, &e, &held, true, 64),
            Err(Reason::Settle.wait_reason(held.mode))
        );
        let capped = in_place(&x1, &spec, &e, &frame(20_000, 6000, 0, 0), true, 64).unwrap();
        assert_eq!(
            capped.mem_cap_mib, 6000,
            "the machine's ceiling caps the grant"
        );
        // a job whose least memory is over the ceiling never fits here (R-G 2 part 2)
        let mut big = spec.clone();
        big.mem_mib.min = 7000;
        assert_eq!(
            in_place(&x1, &big, &e, &frame(20_000, 6000, 0, 0), true, 64),
            Err(WaitReason::BelowFloor {
                need_mib: 7000,
                ceiling_mib: 6000
            })
        );
    }

    // [D] pure (the installed c42, 2026-12-21; backfill approved by the user 2026-12-21): a machine that drains for a
    // head with a backfill window admits a smaller job that ends before the head's room exists; a job that would
    // delay the head is held for it
    #[test]
    fn an_in_place_job_backfills_beside_a_held_head() {
        let mut spec = blank_spec("x1");
        spec.mem_mib = forseti::Range {
            min: 1024,
            max: 8192,
        };
        let x1 = forseti::JobId("x1".into());
        let mut fr = frame(20_000, 0, 0, 0);
        fr.state = State::Hold(Reason::Drain {
            head: forseti::JobId("h".into()),
        });
        fr.backfill = Some(forseti::control::Backfill {
            before_s: 60,
            spare_mib: 0,
        });
        let short = KeyEstimate {
            wall_p95_s: Some(30.0),
            ..est(Some(2000))
        };
        assert!(in_place(&x1, &spec, &short, &fr, true, 64).is_ok());
        let long = KeyEstimate {
            wall_p95_s: Some(600.0),
            ..est(Some(2000))
        };
        assert!(matches!(
            in_place(&x1, &spec, &long, &fr, true, 64),
            Err(WaitReason::HeadProtection(_))
        ));
    }

    // [D] pure (the c42 gate, 2026-12-20: its job waited on "local: room is kept for job X", X itself): a machine that
    // drains for head X keeps the room for X, and X is judged by the room and the pull, never held by its own
    // reservation; another job is held by it
    #[test]
    fn a_job_is_never_held_by_its_own_reservation() {
        let mut spec = blank_spec("x1");
        spec.mem_mib = forseti::Range {
            min: 1024,
            max: 8192,
        };
        let e = est(Some(2000));
        let (x1, x2) = (forseti::JobId("x1".into()), forseti::JobId("x2".into()));
        let mut draining = frame(20_000, 0, 0, 0);
        draining.state = State::Hold(Reason::Drain { head: x1.clone() });
        assert!(
            in_place(&x1, &spec, &e, &draining, true, 64).is_ok(),
            "the head starts in the room kept for it"
        );
        let mut full = frame(1000, 0, 0, 0);
        full.state = draining.state.clone();
        assert!(
            matches!(
                in_place(&x1, &spec, &e, &full, true, 64),
                Err(WaitReason::NoRoom { .. })
            ),
            "with no room yet the head waits for room, not for itself"
        );
        assert_eq!(
            in_place(&x2, &spec, &e, &draining, true, 64),
            Err(WaitReason::HeadProtection(x1)),
            "another job waits for the head"
        );
    }

    proptest! {
        // [D] property (the manager's call, 2026-12-20, as Task 15's admission test): on the serve's pull, in `fill`,
        // the in-place admission and the state frame never disagree: the job starts exactly when the one room formula
        // admits it on that frame
        #[test]
        fn the_in_place_admission_and_the_state_frame_never_disagree(
            free in -4096i64..40_000,
            ceiling in prop_oneof![Just(0u64), 1024u64..40_000],
            need in 0u64..20_000,
            owed in 0u64..10_000,
            min in 0u64..8192,
            p95 in prop::option::of(0u64..16_000),
        ) {
            let mut spec = blank_spec("x1");
            spec.mem_mib = forseti::Range { min, max: forseti::ceiling::AUTO };
            let f = frame(free, ceiling, need, owed);
            let e = est(p95);
            prop_assert_eq!(
                in_place(&forseti::JobId("x1".into()), &spec, &e, &f, true, 64).is_ok(),
                forseti::control::admit_room(&e, min, &f).is_ok()
            );
        }
    }

    /// [D] pure (Task 33): a run noted on battery is flagged; another never is
    #[test]
    fn a_battery_run_is_flagged() {
        saman::entry(|b| {
            let r = LocalRunner::new(b, Admission::Fixed(2), Path::new("/"));
            r.note_battery_run("on-battery");
            assert!(r.ran_on_battery("on-battery"));
            assert!(!r.ran_on_battery("never-started"));
        })
        .unwrap();
    }

    /// [D] pure (Task 33): a setting change reaches a job that is already waiting, because every placement reads the
    /// switches: the laptop is light-only until `heavy_until` is set, and again after it ended.
    #[test]
    fn the_laptop_only_mode_ends_by_itself() {
        saman::entry(|b| {
            let r = LocalRunner::new(b, Admission::Fixed(4), Path::new("/"));
            assert!(r.light_only_at(1000));
            r.set_heavy_until(Some(1600));
            assert!(!r.light_only_at(1000) && r.heavy_mode_at(1000));
            assert!(r.light_only_at(1600), "it ends by itself");
        })
        .unwrap();
    }
}
