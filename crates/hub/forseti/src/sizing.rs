//! The settings of job sizing (`jobs.sizing.*`, the design `2026-12-06-job-sizing` §5.9): one value type for the
//! estimate ([`crate::estimate`]), the grant ([`crate::grant`]), the controller ([`crate::control`]) and the `oom` re-run
//! ([`crate::rerun`]). Every figure here is a default that the first month of rows calibrates.

use serde::{Deserialize, Serialize};

use crate::control::Targets;

/// What a run predicted warm reserves (`warm-reserve`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WarmReserve {
    /// As a cold run: the need.
    Cold,
    /// The key's warm figure × `reserve-margin`.
    Typical,
    /// The warm figure once the key earned it (its last `warm-hits` warm predictions were all hits), else the need.
    #[default]
    Auto,
}

/// What an `oom` end does (`oom-rerun`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RerunMode {
    Off,
    Once,
    #[default]
    Smart,
}

/// What decides what a running job holds ([`crate::grant::held_mib`]): the hub's settings, carried into the attempt's
/// record when the runner admits it, so the runner applies the hub's values and never its own.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct HoldRule {
    pub margin: f64,
    pub floor_mib: u64,
}

impl Default for HoldRule {
    fn default() -> Self {
        SizingSettings::default().hold()
    }
}

/// The sizing settings of a machine, after the layers (user, machine, repository) are resolved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SizingSettings {
    /// `cap = need × cap_margin`.
    pub cap_margin: f64,
    /// A warm reservation is `warm p95 × reserve_margin`.
    pub reserve_margin: f64,
    pub warm_reserve: WarmReserve,
    /// Under `auto`: the last this many warm predictions must all be hits.
    pub warm_hits: usize,
    pub oom_rerun: RerunMode,
    /// `smart`: at most this many `oom` re-runs of one job.
    pub oom_rerun_max: u32,
    /// A censored peak counts as `peak × oom_bump`.
    pub oom_bump: f64,
    /// The cold window: the envelope falls only when this many newer cold rows pass lower.
    pub cold_runs: usize,
    /// A row that measured one of this many biggest units at 80 % of its peak is cold.
    pub heavy_units: usize,
    /// Warm rows kept per key and machine.
    pub keep_warm: usize,
    /// Warm rows older than this are pruned, seconds; the cold window is never pruned by age.
    pub keep_for_s: u64,
    /// The most heavy jobs with no cold row (probes) that run at a time on one machine: an upper bound. A probe starts at
    /// its ceiling and what it holds follows its peak ([`crate::grant::held_mib`]), so how many run is what the
    /// machine's memory budget lets in.
    pub probes: u32,
    /// What a running job holds is `peak so far × hold_margin`, and the key's learned p95 peak `× hold_margin` when it has
    /// one (never below its peak, never above its grant).
    pub hold_margin: f64,
    /// The least a running job's hold falls to, MiB.
    pub hold_floor_mib: u64,
    /// What a heavy job with no cold row of its own starts at, MiB (never over its ceiling): the class figure, about the
    /// largest single process of a Rust build (rustc on the biggest library, ~9 GiB) at `hold-margin`. A job that needs
    /// more is raised ahead of its tokens, or re-run by its `oom`; one that needs less gives the rest back.
    pub probe_start_mib: u64,
    /// A job whose `mem_max` is at least this share of the machine's usable memory is heavy, percent.
    pub heavy_share_pct: u64,
    /// One unit's memory before any peak is measured, MiB.
    pub unit_mib: u64,
    /// The cap of a light job whose key has no cold row, MiB. A heavy one is a probe at the machine's room. One value for
    /// every stage: no stage writes a memory number.
    pub light_cap_mib: u64,
    /// The wait after a pause or an eviction, seconds.
    pub settle_s: u64,
    /// The wait after a memory-fact trigger, seconds (a workstation: 5).
    pub danger_settle_s: u64,
    /// A victim must free this share of the deficit, percent.
    pub free_share_pct: u64,
    /// Sheds of one job by its runners' controllers and its contention OOMs: past it the job is protected (never shed
    /// again; its `oom` needs more than the machine), and one more eviction ends it `evicted` (the store counts them,
    /// [`Basis::evictions`](crate::grant::Basis)).
    pub evict_max: u32,
    /// How many times a job whose attempt ended `infra: setup` goes back to the queue before the next such end fails it
    /// (`infra-setup-max`).
    pub infra_setup_max: u32,
    /// How many times an artifact's build runs again after the progress guard stopped it as a stall (`stall-max`).
    pub stall_max: u32,
    /// The strikes in a row (or within the bench window) that bench a runner (`strikes-to-bench`).
    pub strikes_to_bench: u32,
    /// The checks of a runner in a row that cannot tell, before it is benched (`unknown-checks`).
    pub unknown_checks: u32,
    /// How many times the hub tries to copy the runner bundle to a machine before it says so (`bundle-tries`).
    pub bundle_tries: u32,
    /// What the user keeps free on the machine, MiB (`reserve-mib`, a machine's own key). None: the role's own
    /// ([`crate::Limits::for_role`]).
    pub reserve_mib: Option<u64>,
    /// What the user keeps free on the machine, threads (`reserve-threads`, a machine's own key). None: the profile's own.
    pub reserve_threads: Option<u32>,
    /// What a `shared` machine keeps for its user's working set while the user is away, MiB (`away-reserve-mib`, a
    /// machine's own key). The reserve of that mode is the larger of it and the user session's need.
    pub away_reserve_mib: u64,
    /// What a `dedicated` machine keeps for the operating system beyond its floor, MiB (`dedicated-reserve-mib`, a
    /// machine's own key).
    pub dedicated_reserve_mib: u64,
    /// What a `dedicated` machine keeps free of jobs, in threads (`dedicated-reserve-threads`, a machine's own key).
    pub dedicated_reserve_threads: u32,
    /// The most memory one job may be given on the machine, MiB (`max-job-mib`, a machine's own key). None: no bound.
    pub max_job_mib: Option<u64>,
    /// How far a job's own memory limit stays under the work slice's, MiB (`runaway-margin-mib`, a machine's own key): a
    /// runaway job hits its own limit first, and the kernel ends it alone.
    pub runaway_margin_mib: u64,
    /// The controller's pressure targets per role and mode (`[jobs.sizing.machine.NAME.control]`, the design's 5.3.2).
    pub control: Targets,
    /// A job at `elapsed ≥ near-end × wall_p50` is near its end: the controller acts on it only when no other job runs.
    pub near_end: f64,
    /// The room a cache needs on top of a job's estimate, at least, MiB (`cache-margin-mib`).
    pub cache_margin_mib: u64,
    /// How many windows the head of the queue waits before the hub drains one runner for it (`head-wait-windows`).
    pub head_wait_windows: u32,
    /// The share of the young jobs' growth still to come that `free for jobs` keeps back (`owed-share`).
    pub owed_share: f64,
    /// A job frozen longer than this, seconds, gets the one-job kill and a rerun (`freeze-max`).
    pub freeze_max_s: u64,
}

impl Default for SizingSettings {
    fn default() -> Self {
        SizingSettings {
            cap_margin: 1.2,
            reserve_margin: 1.1,
            warm_reserve: WarmReserve::Auto,
            warm_hits: 5,
            oom_rerun: RerunMode::Smart,
            oom_rerun_max: 3,
            oom_bump: 1.5,
            cold_runs: 3,
            heavy_units: 3,
            keep_warm: 20,
            keep_for_s: 30 * 86_400,
            probes: 4,
            hold_margin: 1.25,
            hold_floor_mib: 2048,
            probe_start_mib: 11_264,
            heavy_share_pct: 25,
            unit_mib: 2048,
            light_cap_mib: 1024,
            settle_s: 15,
            danger_settle_s: 2,
            free_share_pct: 25,
            evict_max: 2,
            infra_setup_max: 2,
            stall_max: 1,
            strikes_to_bench: 2,
            unknown_checks: 3,
            bundle_tries: 3,
            reserve_mib: None,
            reserve_threads: None,
            away_reserve_mib: 1024,
            dedicated_reserve_mib: 0,
            dedicated_reserve_threads: 0,
            max_job_mib: None,
            runaway_margin_mib: 256,
            control: Targets::default(),
            near_end: 0.9,
            cache_margin_mib: 1024,
            head_wait_windows: 3,
            owed_share: 1.0,
            freeze_max_s: 600,
        }
    }
}

impl SizingSettings {
    /// The part of these settings that decides what a running job holds.
    pub fn hold(&self) -> HoldRule {
        HoldRule {
            margin: self.hold_margin,
            floor_mib: self.hold_floor_mib,
        }
    }

    /// The settings a repository's `.drgnx/settings.toml` may set: only what makes the rules safer. Each field of
    /// REPO that is less safe than SELF's is ignored (a lower `cap_margin` or `oom_bump`, fewer `cold_runs`, a shorter
    /// `settle`, more `probes`); the rest is the safer of the two. The returned list names each field it refused.
    pub fn only_safer(&self, repo: &SizingSettings) -> (SizingSettings, Vec<&'static str>) {
        let mut out = self.clone();
        let mut refused = vec![];
        let mut take =
            |name: &'static str, ok: bool, apply: &mut dyn FnMut(&mut SizingSettings)| {
                if ok {
                    apply(&mut out);
                } else {
                    refused.push(name);
                }
            };
        let (cap_margin, oom_bump) = (repo.cap_margin, repo.oom_bump);
        take("cap-margin", cap_margin >= self.cap_margin, &mut |o| {
            o.cap_margin = cap_margin
        });
        take("oom-bump", oom_bump >= self.oom_bump, &mut |o| {
            o.oom_bump = oom_bump
        });
        let cold_runs = repo.cold_runs;
        take("cold-runs", cold_runs >= self.cold_runs, &mut |o| {
            o.cold_runs = cold_runs
        });
        let settle = repo.settle_s;
        take("settle", settle >= self.settle_s, &mut |o| {
            o.settle_s = settle
        });
        let probes = repo.probes;
        take("probes", probes <= self.probes, &mut |o| o.probes = probes);
        let (margin, floor) = (repo.hold_margin, repo.hold_floor_mib);
        take("hold-margin", margin >= self.hold_margin, &mut |o| {
            o.hold_margin = margin
        });
        take("hold-floor", floor >= self.hold_floor_mib, &mut |o| {
            o.hold_floor_mib = floor
        });
        let start = repo.probe_start_mib;
        take("probe-start", start >= self.probe_start_mib, &mut |o| {
            o.probe_start_mib = start
        });
        let light = repo.light_cap_mib;
        take("light-cap", light >= self.light_cap_mib, &mut |o| {
            o.light_cap_mib = light
        });
        // a retry count: fewer retries is safer, so a project may lower one and never raise it
        let (setup, stall, strikes, unknown, bundle) = (
            repo.infra_setup_max,
            repo.stall_max,
            repo.strikes_to_bench,
            repo.unknown_checks,
            repo.bundle_tries,
        );
        take("infra-setup-max", setup <= self.infra_setup_max, &mut |o| {
            o.infra_setup_max = setup
        });
        take("stall-max", stall <= self.stall_max, &mut |o| {
            o.stall_max = stall
        });
        take(
            "strikes-to-bench",
            strikes <= self.strikes_to_bench,
            &mut |o| o.strikes_to_bench = strikes,
        );
        take("unknown-checks", unknown <= self.unknown_checks, &mut |o| {
            o.unknown_checks = unknown
        });
        take("bundle-tries", bundle <= self.bundle_tries, &mut |o| {
            o.bundle_tries = bundle
        });
        // the reserve is the machine's own: a project never sets it
        take(
            "reserve-mib",
            repo.reserve_mib == self.reserve_mib,
            &mut |_| {},
        );
        take(
            "reserve-threads",
            repo.reserve_threads == self.reserve_threads,
            &mut |_| {},
        );
        // the other machine keys are the machine's own too
        take(
            "away-reserve-mib",
            repo.away_reserve_mib == self.away_reserve_mib,
            &mut |_| {},
        );
        take(
            "dedicated-reserve-mib",
            repo.dedicated_reserve_mib == self.dedicated_reserve_mib,
            &mut |_| {},
        );
        take(
            "dedicated-reserve-threads",
            repo.dedicated_reserve_threads == self.dedicated_reserve_threads,
            &mut |_| {},
        );
        take(
            "max-job-mib",
            repo.max_job_mib == self.max_job_mib,
            &mut |_| {},
        );
        take(
            "runaway-margin-mib",
            repo.runaway_margin_mib == self.runaway_margin_mib,
            &mut |_| {},
        );
        // the controller's targets are the machine's own; of its knobs a project may only make the rules safer: a larger
        // share of the growth to come kept back, a shorter freeze before the one-job kill, a later near end, a larger cache
        // margin and a shorter wait of the head
        take("control", repo.control == self.control, &mut |_| {});
        let (share, freeze_max) = (repo.owed_share, repo.freeze_max_s);
        take("owed-share", share >= self.owed_share, &mut |o| {
            o.owed_share = share
        });
        take("freeze-max", freeze_max <= self.freeze_max_s, &mut |o| {
            o.freeze_max_s = freeze_max
        });
        let (near, cache, head) = (repo.near_end, repo.cache_margin_mib, repo.head_wait_windows);
        take("near-end", near >= self.near_end, &mut |o| {
            o.near_end = near
        });
        take(
            "cache-margin-mib",
            cache >= self.cache_margin_mib,
            &mut |o| o.cache_margin_mib = cache,
        );
        take(
            "head-wait-windows",
            head <= self.head_wait_windows,
            &mut |o| o.head_wait_windows = head,
        );
        (out, refused)
    }
}
