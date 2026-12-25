//! The settings of job sizing (`jobs.sizing.*`, the design `2026-12-06-job-sizing` §5.9): one value type for the
//! estimate ([`crate::estimate`]), the controller ([`crate::control`]) and the `oom` re-run ([`crate::rerun`]). Every
//! figure here is a default that the first month of rows calibrates. The keys of the old grant are gone (allocator
//! design 5.7); the figure that stays is fixed in its owner: [`crate::estimate::OOM_BUMP`].

use serde::{Deserialize, Serialize};

use crate::control::Targets;

/// The keys of the `jobs.sizing` table, as the user writes them (§5.9), besides `machine` (a table of a machine's own
/// keys). The settings layer refuses any other key at set time with its name; the hub's decoder reads each of these.
pub const SIZING_KEYS: [&str; 27] = [
    "warm-hits",
    "oom-rerun",
    "oom-rerun-max",
    "evict-max",
    "infra-setup-max",
    "stall-max",
    "build-again-max",
    "strikes-to-bench",
    "unknown-checks",
    "bundle-tries",
    "reserve-mib",
    "reserve-threads",
    "away-reserve-mib",
    "dedicated-reserve-mib",
    "dedicated-reserve-threads",
    "max-job-mib",
    "runaway-margin-mib",
    "control",
    "near-end",
    "cache-margin-mib",
    "head-wait-windows",
    "owed-share",
    "freeze-max",
    "merge",
    "history",
    "link",
    "store",
];

/// The runner link's timers (`jobs.sizing.link`, R14 of the control-loops inventory; a machine may set its own): the hub pings
/// the runner every `ping-s` seconds, and each side calls the link lost after `lost-s` seconds without a frame. The hub
/// reads them when a link starts; the runner gets them in the `machine` frame. A runner that has no `machine` frame yet
/// uses the defaults, which are the same on both sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Link {
    pub ping_s: u64,
    pub lost_s: u64,
}

impl Default for Link {
    fn default() -> Link {
        Link {
            ping_s: 10,
            lost_s: 45,
        }
    }
}

impl Link {
    /// SELF with a ping of 1 s at least and a lost bound of two pings at least: one late ping never loses a link.
    pub fn sane(self) -> Link {
        let ping_s = self.ping_s.max(1);
        Link {
            ping_s,
            lost_s: self.lost_s.max(2 * ping_s),
        }
    }

    pub fn ping(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.ping_s)
    }

    pub fn lost(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.lost_s)
    }
}

/// The job store writer's back-pressure (`jobs.sizing.store`, R12 of the control-loops inventory), read as the hub's
/// machine (`local`) has it. While more than `depth-max` batches wait for the writer, or the oldest waits longer than
/// `age-max-s`, the queue decides no new start (`StoreBehind`); it starts again once both are at half or less (the
/// hysteresis, so a writer at the bound does not flip the hold at each batch). An ask waits `ask-bound-s` for the ack of
/// its batch before it gets `StoreTooSlow`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct StoreBounds {
    pub depth_max: u64,
    pub age_max_s: u64,
    pub ask_bound_s: u64,
}

impl Default for StoreBounds {
    fn default() -> StoreBounds {
        StoreBounds {
            depth_max: 256,
            age_max_s: 30,
            ask_bound_s: 30,
        }
    }
}

impl StoreBounds {
    /// SELF with every bound at 1 at least.
    pub fn sane(self) -> StoreBounds {
        StoreBounds {
            depth_max: self.depth_max.max(1),
            age_max_s: self.age_max_s.max(1),
            ask_bound_s: self.ask_bound_s.max(1),
        }
    }

    pub fn ask_bound(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.ask_bound_s)
    }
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

/// The sizing settings of a machine, after the layers (user, machine, repository) are resolved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SizingSettings {
    /// The newest this many runs of a key on a machine must all be warm for the key to be warm ([`crate::warm::mode`]).
    pub warm_hits: usize,
    pub oom_rerun: RerunMode,
    /// `smart`: at most this many `oom` re-runs of one job.
    pub oom_rerun_max: u32,
    /// Sheds of one job by its runners' controllers and its contention OOMs: past it the job is protected (never shed
    /// again; its `oom` needs more than the machine), and one more eviction ends it `evicted` (the store counts them,
    /// [`Basis::evictions`](crate::grant::Basis)).
    pub evict_max: u32,
    /// How many times a job whose attempt ended `infra: setup` goes back to the queue before the next such end fails it
    /// (`infra-setup-max`).
    pub infra_setup_max: u32,
    /// How many times an artifact's build runs again after the progress guard stopped it as a stall (`stall-max`).
    pub stall_max: u32,
    /// How many times a build runs again for a check whose jobs need its result when that result is lost
    /// (`build-again-max`); one more loss ends the jobs `infra` with each reason.
    pub build_again_max: u32,
    /// The strikes in a row (or within the bench window) that bench a runner (`strikes-to-bench`).
    pub strikes_to_bench: u32,
    /// The checks of a runner in a row that cannot tell, before it is benched (`unknown-checks`).
    pub unknown_checks: u32,
    /// How many times the hub tries to copy the runner bundle to a machine before it says so (`bundle-tries`).
    pub bundle_tries: u32,
    /// What the user keeps free on the machine, MiB (`reserve-mib`, a machine's own key). None: the role's own
    /// ([`crate::Limits::for_role`]).
    pub reserve_mib: Option<u64>,
    /// What the user keeps free on the machine, threads (`reserve-threads`, a machine's own key). None: the role's own.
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
    /// A job at `elapsed ≥ near-end × wall_p50` is near its end until its `wall_p95`: the controller acts on it only when no
    /// other job runs.
    pub near_end: f64,
    /// The room a cache needs on top of a job's estimate, at least, MiB (`cache-margin-mib`).
    pub cache_margin_mib: u64,
    /// How many windows the head of the queue waits before the hub drains one runner for it (`head-wait-windows`).
    pub head_wait_windows: u32,
    /// The share of the young jobs' growth still to come that `free for jobs` keeps back (`owed-share`).
    pub owed_share: f64,
    /// A job frozen longer than this, seconds, gets the one-job kill and a rerun (`freeze-max`).
    pub freeze_max_s: u64,
    /// The output pool's settle scheduler: its IO targets, its budget and its stack bound (`merge`, docs/develop/
    /// sleipnir.md "The settle scheduler").
    pub merge: crate::settle::Table,
    /// The history's counts (`history`): how many runs each figure reads, the default time, the CPU limit's rules.
    pub history: crate::history::Counts,
    /// The runner link's timers (`link`).
    pub link: Link,
    /// The job store writer's back-pressure (`store`).
    pub store: StoreBounds,
}

impl Default for SizingSettings {
    fn default() -> Self {
        SizingSettings {
            warm_hits: 5,
            oom_rerun: RerunMode::Smart,
            oom_rerun_max: 3,
            evict_max: 2,
            infra_setup_max: 2,
            stall_max: 1,
            build_again_max: 2,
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
            merge: crate::settle::Table::default(),
            history: crate::history::Counts::default(),
            link: Link::default(),
            store: StoreBounds::default(),
        }
    }
}

impl SizingSettings {
    /// The settings a repository's `.drgnx/settings.toml` may set: only what makes the rules safer. Each field of
    /// REPO that is less safe than SELF's is ignored (more retries, a lower `owed_share`, a longer `freeze_max`); the rest
    /// is the safer of the two. The returned list names each field it refused.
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
        // a retry count: fewer retries is safer, so a project may lower one and never raise it
        let (setup, stall, again, strikes, unknown, bundle) = (
            repo.infra_setup_max,
            repo.stall_max,
            repo.build_again_max,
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
        take("build-again-max", again <= self.build_again_max, &mut |o| {
            o.build_again_max = again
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
        // the settle scheduler's disk budget and stack bound are the machine's own, as the controller's targets
        take("merge", repo.merge == self.merge, &mut |_| {});
        // the history's counts, the link's timers and the store's bounds are the user's and the machine's, never a
        // project's
        take("history", repo.history == self.history, &mut |_| {});
        take("link", repo.link == self.link, &mut |_| {});
        take("store", repo.store == self.store, &mut |_| {});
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
