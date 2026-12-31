//! The disk guard begins early and works in small steps (docs/develop/sleipnir.md, "Disk and caches").
//!
//! - A job's end takes the job folders that are past their `keep`, also while other jobs run. The plan's own age step waits
//!   for an idle machine, and a busy runner had hundreds of folders when the disk was full.
//! - A pass that is over its time (`disk.max-pass`) stops after a removal and owes a disk event: the reports, the orders and
//!   the next job's room get their turn between two passes.

use super::attempts;
use super::disk::{live_ids, plan_pins};
use super::work::Ctx;
use crate::sync::guard::{Df, Evicted, Pins, over_time};
use crate::sync::register::{Register, epoch_s};
use forseti::disk::ItemKind;
use forseti::disk::pass as fpass;
use forseti::disk::plan::{self as fplan, Pass, PlanPins};
use forseti::disk::policy::{Check, DiskPolicy};
use std::collections::BTreeSet;
use std::time::Duration;

/// P for the hub's order: the whole of it is carried out, whatever its time (the hub waits for one answer to it).
pub(super) fn with_no_time(p: DiskPolicy) -> DiskPolicy {
    DiskPolicy { max_pass_s: 0, ..p }
}

/// Whether a pass that BEGAN then left removals of its PLAN that are due now: it was over its time under POLICY, or its age step
/// was full. Only a pass that removed something (DONE) leaves any: one that could not would run for ever.
pub(super) fn leaves_more(
    plan: &[fplan::Evict],
    done: &[Evicted],
    began: Duration,
    policy: &DiskPolicy,
) -> bool {
    let full = plan.len() >= policy.max_removals as usize && plan.iter().any(|e| e.step == 6);
    done.iter().any(|e| e.refused.is_none()) && (full || over_time(began, policy))
}

impl Ctx {
    /// The job folders of REG that are past their `keep` (or `max-age`) at PASS and that no hub waits for: their attempt's
    /// record is closed. PINS hold what runs and what is pinned. The records are read one by one, as they are asked for.
    fn aged<'a>(
        &'a self,
        b: &'a saman::Blocking,
        reg: &Register,
        (pass, pins, policy): (&Pass, &PlanPins, &DiskPolicy),
    ) -> impl Iterator<Item = fplan::Evict> + 'a {
        fplan::aged(pass, &reg.kept(), pins, policy, ItemKind::JobFolder)
            .into_iter()
            .filter(move |e| {
                attempts::read_meta(b, &self.cfg.root.join(&e.id)).is_ok_and(|m| m.record.over())
            })
    }

    /// Why a pass is due for the age of REG's job folders alone, if it is.
    pub(super) fn aged_due(
        &self,
        b: &saman::Blocking,
        reg: &Register,
        policy: &DiskPolicy,
        df: Df,
        (pins, held): (&Pins, BTreeSet<String>),
    ) -> Option<fpass::Why> {
        let root = &self.cfg.root;
        let pins = plan_pins(b, root, pins, live_ids(b, root, pins, held));
        let pass = Pass {
            df,
            trash_pending: 0,
            idle: false,
            now: epoch_s(),
        };
        self.aged(b, reg, (&pass, &pins, policy))
            .next()
            .map(|_| fpass::Why::Aged)
    }

    /// The job folders past their `keep` join PLAN, as many as a pass may still remove.
    pub(super) fn add_aged(
        &self,
        b: &saman::Blocking,
        reg: &Register,
        plan: &mut Vec<fplan::Evict>,
        by: (&Pass, &PlanPins, &DiskPolicy),
    ) {
        let room = (by.2.max_removals as usize).saturating_sub(plan.len());
        let planned: BTreeSet<String> = plan.iter().map(|e| e.id.clone()).collect();
        plan.extend(
            self.aged(b, reg, by)
                .filter(|e| !planned.contains(&e.id))
                .take(room),
        );
    }
}

/// When the free-space check reads the disk next (spec §6.3), for writers outside drgnx: `auto` at
/// `clamp((F - F_low) / fill rate / 4, 1 min, 30 min)` (30 min with no fill rate or a disk that does not fill), `every`
/// at its own interval, `events` never.
pub fn check_interval(
    check: Check,
    free: u64,
    clean_below: u64,
    fill_rate: Option<f64>,
) -> Option<Duration> {
    const MIN_S: f64 = 60.0;
    const MAX_S: f64 = 1800.0;
    match check {
        Check::Events => None,
        Check::Every(s) => Some(Duration::from_secs(s)),
        Check::Auto => {
            let s = match fill_rate {
                _ if free <= clean_below => MIN_S,
                Some(rate) if rate > 0.0 => {
                    ((free - clean_below) as f64 / rate / 4.0).clamp(MIN_S, MAX_S)
                }
                // no fill rate yet, or a disk that empties
                _ => MAX_S,
            };
            Some(Duration::from_secs(s as u64))
        }
    }
}
