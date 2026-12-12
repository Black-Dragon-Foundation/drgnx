//! The settings of job sizing (`jobs.sizing.*`, the design `2026-12-06-job-sizing` §5.9): one value type for the
//! estimate ([`crate::estimate`]), the grant ([`crate::grant`]), the ladder ([`crate::ladder`]) and the `oom` re-run
//! ([`crate::rerun`]). Every figure here is a default that the first month of rows calibrates.

use serde::{Deserialize, Serialize};

use crate::trigger::Triggers;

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
    /// Heavy jobs with no cold row run at a time on one machine.
    pub probes: u32,
    /// A job whose `mem_max` is at least this share of the machine's usable memory is heavy, percent.
    pub heavy_share_pct: u64,
    /// One unit's memory before any peak is measured, MiB.
    pub unit_mib: u64,
    /// The wait after a pause or an eviction, seconds.
    pub settle_s: u64,
    /// The wait after a memory-fact trigger, seconds (a workstation: 5).
    pub danger_settle_s: u64,
    /// A victim must free this share of the deficit, percent.
    pub free_share_pct: u64,
    /// Evictions of one job by its runners' memory ladders: the hub ends a job `evicted` at the one that reaches it (the
    /// store counts them, [`Basis::evictions`](crate::grant::Basis)).
    pub evict_max: u32,
    pub triggers: Triggers,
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
            probes: 1,
            heavy_share_pct: 25,
            unit_mib: 2048,
            settle_s: 15,
            danger_settle_s: 2,
            free_share_pct: 25,
            evict_max: 2,
            triggers: Triggers::default(),
        }
    }
}

impl SizingSettings {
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
        (out, refused)
    }
}
