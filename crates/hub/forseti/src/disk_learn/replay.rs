//! The recorded disk jobs run once more, with another limit: how long each would have taken, its waiting for a place
//! included. The speeds come from the recorded looks ([`Curve`]); the real start of a job is its arrival, so the time that
//! it waited in the queue before that is in no figure. It shows a direction, not a number to rely on.

use super::{LOOK_S, Look, Rule, Run, State};
use std::collections::BTreeMap;

/// How many disk jobs may run at one time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    None,
    Fixed(u32),
    /// The rule learns it while the replay goes.
    Learned,
}

/// What a replay gives: how many jobs, and their times from arrival to end, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Times {
    pub jobs: usize,
    pub mean_s: f64,
    /// 90 % of the jobs are not over this.
    pub p90_s: f64,
}

/// How many of N disk jobs together only wait, from the looks that count.
pub struct Curve(BTreeMap<u32, f64>);

impl Curve {
    pub fn of(looks: &[Look]) -> Curve {
        let mut sums: BTreeMap<u32, (f64, u32)> = BTreeMap::new();
        for l in looks.iter().filter(|l| l.skip.is_none() && l.running > 0) {
            let e = sums.entry(l.running).or_default();
            e.0 += l.waiting;
            e.1 += 1;
        }
        Curve(
            sums.into_iter()
                .map(|(n, (sum, looks))| (n, sum / f64::from(looks)))
                .collect(),
        )
    }

    /// The measured part: the disk jobs together, and how many of them only waited.
    pub fn points(&self) -> impl Iterator<Item = (u32, f64)> + '_ {
        self.0.iter().map(|(n, w)| (*n, *w))
    }

    /// How many of N only wait. For an N that was not measured, the work done is that of the nearest smaller one: one more
    /// job then adds only waiting.
    fn waiting(&self, n: u32) -> f64 {
        let (at, w) = self.0.range(..=n).next_back().map_or_else(
            || (n, self.0.values().next().copied().unwrap_or(0.0)),
            |(at, w)| (*at, *w),
        );
        // a job that waits always would never end
        (f64::from(n) - (f64::from(at) - w)).clamp(0.0, f64::from(n) * 0.95)
    }

    /// The share of its full speed that each of N jobs has.
    fn speed(&self, n: u32) -> f64 {
        1.0 - self.waiting(n) / f64::from(n.max(1))
    }
}

/// How long RUN would take if it never waited for the disk, in seconds: none while it runs, or with its facts missing. A
/// frozen minute is no work.
fn work_s(run: &Run) -> Option<f64> {
    let minutes = run.minutes.as_ref().filter(|_| run.has_facts())?;
    let wall = run.ended?.saturating_sub(run.started) as f64;
    let sum = |f: fn(&super::Minute) -> u64, frozen: bool| -> f64 {
        let of = minutes.iter().filter(|m| m.frozen == frozen);
        of.map(f).sum::<u64>() as f64 / 1000.0
    };
    let measured = sum(|m| m.ms, false);
    let waited = if measured > 0.0 {
        (sum(|m| m.wait_ms, false) / measured).min(1.0)
    } else {
        0.0
    };
    let ran = (wall - sum(|m| m.ms, true)).max(1.0);
    Some((ran * (1.0 - waited)).max(1.0))
}

struct Job {
    arrived: f64,
    priority: u8,
    work: f64,
}

/// The disk jobs of RUNS at the speeds of LOOKS, with LIMIT. None: there is no such job with its facts.
pub fn replay(runs: &[Run], looks: &[Look], limit: Limit, rule: &Rule) -> Option<Times> {
    let curve = Curve::of(looks);
    let mut coming: Vec<Job> = runs
        .iter()
        .filter(|r| r.disk_job && !r.by_hand)
        .filter_map(|r| {
            Some(Job {
                arrived: r.started as f64,
                priority: r.priority,
                work: work_s(r)?,
            })
        })
        .collect();
    // the next one is the last of the list
    coming.sort_by(|a, b| b.arrived.total_cmp(&a.arrived));
    let mut now = coming.last()?.arrived;
    let mut next_look = now + LOOK_S as f64;
    let mut st = State::start(rule);
    let (mut waits, mut running): (Vec<Job>, Vec<Job>) = (vec![], vec![]);
    let mut took: Vec<f64> = vec![];
    loop {
        while coming.last().is_some_and(|j| j.arrived <= now) {
            waits.extend(coming.pop());
        }
        let places = match limit {
            Limit::None => usize::MAX,
            Limit::Fixed(n) => n as usize,
            Limit::Learned => st.limit as usize,
        };
        // the most urgent first, then the oldest
        waits.sort_by(|a, b| {
            let by = b.priority.cmp(&a.priority);
            by.then(b.arrived.total_cmp(&a.arrived))
        });
        while running.len() < places
            && let Some(j) = waits.pop()
        {
            running.push(j);
        }
        let n = running.len() as u32;
        let speed = curve.speed(n);
        let ends = running
            .iter()
            .map(|j| now + j.work / speed)
            .min_by(f64::total_cmp);
        let next = match (ends, coming.last().map(|j| j.arrived)) {
            (None, None) => break,
            (None, Some(a)) => {
                // nobody runs: no look before the next job
                next_look = a + LOOK_S as f64;
                a
            }
            (Some(e), a) => e.min(a.unwrap_or(f64::MAX)).min(next_look),
        };
        for j in &mut running {
            j.work -= (next - now) * speed;
        }
        now = next;
        running.retain(|j| {
            let over = j.work <= 1e-6;
            if over {
                took.push(now - j.arrived);
            }
            !over
        });
        if now >= next_look {
            next_look += LOOK_S as f64;
            let look = Look {
                at: now as u64,
                running: n,
                waiting: curve.waiting(n),
                queued: !waits.is_empty(),
                skip: None,
                first: None,
            };
            st = st.after(&look, rule);
        }
    }
    took.sort_by(f64::total_cmp);
    let at = (took.len() * 9).div_ceil(10).saturating_sub(1);
    Some(Times {
        jobs: took.len(),
        mean_s: took.iter().sum::<f64>() / took.len() as f64,
        p90_s: *took.get(at)?,
    })
}
