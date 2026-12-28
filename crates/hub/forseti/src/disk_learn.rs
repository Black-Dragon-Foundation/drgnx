//! What a machine's disk can do, learned from the recorded runs of its jobs (docs/develop/forseti.md, "The disk's
//! recording"). The runner measures facts only ([`Minute`]), the hub keeps them ([`Run`]), and this module works out
//! the learned limit of the disk-heavy jobs ([`learned`]) and reports what it would have decided.
//!
//! **This module only computes.** The hub applies the number to its offers (`leidangr`'s `queue/disk_limit.rs`, its one
//! writer); no module here starts or holds a job.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod replay;
mod windows;
mod words;
pub use replay::{Limit, Times, replay};
pub use windows::Windows;
pub use words::{Acting, Span, report};

/// The length of a look, in seconds. The runner's minutes begin and end at whole minutes of the clock, so the minutes of
/// all its jobs cover the same time.
pub const LOOK_S: u64 = 60;

/// The runs of this much time, in seconds, teach the number that the hub applies. A number moves one at a time and fast,
/// so older runs add nothing to it.
pub const LIMIT_WINDOW_S: u64 = 2 * 86_400;

/// The lowest number of disk jobs that a machine is limited to, and the number that it has before anything is learned.
/// With fewer at one time the jobs take longer in all: in the replay of 447 disk jobs of the desktop the mean time was
/// 366 s at 3, 242 s with no limit and 233 s at 6 (2026-12-28). The rule raises a number over it; nothing caps it.
pub const LOWEST_LIMIT: u32 = 6;

/// The most minutes that one run keeps; a longer run says only how long it was after them.
pub const MAX_MINUTES: usize = 360;

/// The most time that one minute has, ms. A read that came late gives a longer one; with much more the minutes between
/// were not measured, and it teaches nothing.
pub const MOST_MS: u64 = LOOK_S * 1500;

/// One minute of one job on its runner, as measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "[u64; 9]", into = "[u64; 9]")]
pub struct Minute {
    /// The end of the minute, in seconds since the epoch (a multiple of [`LOOK_S`]).
    pub at: u64,
    /// How much of it was measured, ms: less for a job that began or ended in it, more when a look came late.
    pub ms: u64,
    /// How long all processes of the job waited for the disk in it, ms.
    pub wait_ms: u64,
    pub read_mib: u64,
    pub written_mib: u64,
    /// What the whole machine read and wrote in the same time, MiB; 0: not measured.
    pub machine_mib: u64,
    /// The job was frozen in it.
    pub frozen: bool,
    /// The user had paused a job on this machine in it.
    pub by_hand: bool,
    /// The machine's windows that closed in it, the same for each job that ran.
    pub windows: Windows,
}

impl Minute {
    /// Whether it is so long that minutes were not measured: nobody knows how its waiting lies in them.
    fn gap(&self) -> bool {
        self.ms > MOST_MS
    }
}

impl From<[u64; 9]> for Minute {
    fn from(a: [u64; 9]) -> Minute {
        let [
            at,
            ms,
            wait_ms,
            read_mib,
            written_mib,
            machine_mib,
            frozen,
            by_hand,
            windows,
        ] = a;
        Minute {
            at,
            ms,
            wait_ms,
            read_mib,
            written_mib,
            machine_mib,
            frozen: frozen != 0,
            by_hand: by_hand != 0,
            windows: Windows(windows),
        }
    }
}

impl From<Minute> for [u64; 9] {
    fn from(m: Minute) -> [u64; 9] {
        [
            m.at,
            m.ms,
            m.wait_ms,
            m.read_mib,
            m.written_mib,
            m.machine_mib,
            u64::from(m.frozen),
            u64::from(m.by_hand),
            m.windows.0,
        ]
    }
}

/// One attempt that ran on a runner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub job: String,
    /// Its priority's number: a lower one is more urgent.
    pub priority: u8,
    /// Seconds since the epoch.
    pub started: u64,
    /// None: it runs now.
    pub ended: Option<u64>,
    /// Whether the runs of its key said at its start that it is a disk job ([`is_disk_job`]).
    pub disk_job: bool,
    /// The user paused it, while it waited or while it ran.
    pub by_hand: bool,
    /// The hub heard of its start later (the runner's word was lost with the link): what it called the job is from then.
    pub late: bool,
    /// What it read and wrote, MiB; none: no result said it (killed with its runner, or lost).
    pub io_mib: Option<(u64, u64)>,
    /// None: no result came, or its runner measured none ([`Missing`]).
    pub minutes: Option<Vec<Minute>>,
}

/// The figures of the rule. They are first guesses from one week of history; the recording is there to correct them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rule {
    /// The limit before anything is learned: a machine with too few facts has it.
    pub start: u32,
    /// The limit is never under this: with fewer disk jobs at one time the jobs take much longer (measured).
    pub floor: u32,
    /// A job is a disk job from this much on, MiB.
    pub disk_mib: u64,
    /// How many of the last runs of a key say it.
    pub rows: usize,
    /// Under this many jobs that only wait, for `low_looks` looks, the limit goes up.
    pub low: f64,
    pub low_looks: u32,
    /// Over this many, for `high_looks` looks, it goes down.
    pub high: f64,
    pub high_looks: u32,
    /// The first job of the order is protected when it waits for more than this share of a look, until it is under `calm`.
    pub suffers: f64,
    pub calm: f64,
    /// The share of the disk's bytes that are not from the jobs, over which a look teaches nothing.
    pub others: f64,
    /// A day has enough load from this many starts beside three or more disk jobs on.
    pub day_starts: usize,
    /// How many such days the figures need, each with a minute that can teach. They need not follow each other.
    pub days_needed: usize,
}

impl Default for Rule {
    fn default() -> Rule {
        Rule {
            start: LOWEST_LIMIT,
            floor: LOWEST_LIMIT,
            disk_mib: 1000,
            rows: 10,
            low: 0.75,
            low_looks: 3,
            high: 1.5,
            high_looks: 2,
            suffers: 0.5,
            calm: 0.35,
            others: 0.25,
            day_starts: 5,
            days_needed: 7,
        }
    }
}

/// Whether the last runs of a key, whose IO in MiB is IO_MIB (the newest last), say that it is a disk job: the upper
/// quartile of the last [`Rule::rows`]. A key with no runs counts as one.
pub fn is_disk_job(io_mib: &[u64], rule: &Rule) -> bool {
    let mut last: Vec<u64> = io_mib.iter().rev().take(rule.rows).copied().collect();
    last.sort_unstable();
    let at = (last.len() * 3).div_ceil(4).saturating_sub(1);
    last.get(at).is_none_or(|v| *v >= rule.disk_mib)
}

/// Why a look teaches nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Skip {
    /// The user had paused a job there.
    ByHand,
    /// A job was frozen.
    Frozen,
    /// The facts of a disk job that ran in it are missing.
    Missing,
    /// Minutes before it were not measured, and are in one long one.
    Gap,
    /// A disk job was in its first minute.
    Young,
    /// More of the disk's bytes than [`Rule::others`] were not from the jobs.
    Others,
}

/// One minute of a machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub at: u64,
    /// The disk jobs that ran at its end.
    pub running: u32,
    /// How many of them only waited for the disk: the sum of their shares.
    pub waiting: f64,
    /// A disk job waited for a place in it ([`mark_waited`]). The hub records it; the replay has it too.
    pub queued: bool,
    pub skip: Option<Skip>,
    /// The most urgent disk job that ran, and the share of the look that it waited.
    pub first: Option<(String, f64)>,
}

/// What the rule has learned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub limit: u32,
    low: u32,
    high: u32,
}

impl State {
    pub fn start(rule: &Rule) -> State {
        State {
            limit: rule.start.max(rule.floor),
            low: 0,
            high: 0,
        }
    }

    /// The state after LOOK. A look with more disk jobs than the limit can only raise it: how much they wait together
    /// says nothing of the smaller number that the limit would let run.
    pub fn after(self, look: &Look, rule: &Rule) -> State {
        if look.skip.is_some() || look.running == 0 {
            return self;
        }
        let wanted = look.running > self.limit || (look.running == self.limit && look.queued);
        let calm = State {
            limit: self.limit,
            low: 0,
            high: 0,
        };
        if look.waiting < rule.low && wanted {
            let low = self.low + 1;
            if low < rule.low_looks {
                return State { low, ..calm };
            }
            return State {
                limit: self.limit + 1,
                ..calm
            };
        }
        if look.waiting > rule.high && look.running <= self.limit {
            let high = self.high + 1;
            if high < rule.high_looks {
                return State { high, ..calm };
            }
            return State {
                limit: self.limit.saturating_sub(1).max(rule.floor),
                ..calm
            };
        }
        calm
    }
}

/// What the rule would have done with a disk job at its start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Would {
    Start,
    /// As many disk jobs as the limit ran.
    Full {
        running: u32,
        limit: u32,
    },
    /// The most urgent disk job waited for the disk for this share of its time.
    Protect {
        share: f64,
    },
}

/// One start of a disk job, and what the rule would have done. The job started all the same.
#[derive(Clone, Debug, PartialEq)]
pub struct Shadow {
    pub job: String,
    pub at: u64,
    /// The disk jobs beside it at its start.
    pub beside: u32,
    pub limit: u32,
    pub would: Would,
    /// The user had paused this job, or another on the machine just before: it counts in no figure.
    pub by_hand: bool,
    /// This run and each disk job beside it have their facts. Known only later: for the count of the days, and in no
    /// decision.
    pub facts: bool,
}

/// Why a run that ended has not its facts, as far as its row says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// Its row has no figure: no result came, or a result with no minutes of a job that moved nothing. The row cannot tell
    /// them apart.
    NoFigures,
    /// Its result has no minutes: the pressure triggers of its machine are not armed, or its runner has another
    /// version.
    NotMeasured,
    /// Its minutes have a gap: a new link starts the measuring again.
    LinkBroke,
    /// Its minutes have no gap and do not cover its time: a machine that slept does not count the sleep.
    NotCovered,
}

impl Run {
    /// Why its facts are missing; none: they are there, or it runs still.
    pub fn missing(&self) -> Option<Missing> {
        if self.ended.is_none() || self.has_facts() {
            return None;
        }
        let minutes = self.minutes.as_deref().unwrap_or_default();
        Some(if minutes.iter().any(Minute::gap) {
            Missing::LinkBroke
        } else if self.minutes.is_some() {
            Missing::NotCovered
        } else if self.io_mib.is_some() {
            Missing::NotMeasured
        } else {
            Missing::NoFigures
        })
    }

    /// Whether its facts are there: its minutes cover its time, but for the two at its ends. A runner that started again
    /// lost the ones before: they are one long gap, which covers nothing.
    pub fn has_facts(&self) -> bool {
        let Some(minutes) = &self.minutes else {
            return false;
        };
        let measured: u64 = minutes.iter().filter(|m| !m.gap()).map(|m| m.ms).sum();
        let ran_s = self
            .ended
            .map_or(0, |e| e.saturating_sub(self.started + 2 * LOOK_S));
        // a run longer than its list has facts for its first hours; the later minutes are missing one by one
        measured >= ran_s * 1000 || minutes.len() >= MAX_MINUTES
    }

    /// Its end, or the end of time while it runs.
    fn end(&self) -> u64 {
        self.ended.unwrap_or(u64::MAX)
    }

    /// From when it counts as a disk job: its start when its key said so, else the first minute at whose end it had moved
    /// as much as one. None: never.
    fn counts_from(&self, rule: &Rule) -> Option<u64> {
        if self.disk_job {
            return Some(self.started);
        }
        let mut moved = 0;
        let minutes = self.minutes.as_deref().unwrap_or_default();
        minutes.iter().find_map(|m| {
            moved += m.read_mib + m.written_mib;
            (moved >= rule.disk_mib).then_some(m.at)
        })
    }
}

/// A run with the time from when it counts.
struct Counted<'a> {
    run: &'a Run,
    from: u64,
}

fn counted<'a>(runs: &'a [Run], rule: &Rule) -> Vec<Counted<'a>> {
    runs.iter()
        .filter_map(|run| run.counts_from(rule).map(|from| Counted { run, from }))
        .collect()
}

/// The looks of the machine whose runs are RUNS, the oldest first: one for each minute in which a job was measured.
pub fn looks(runs: &[Run], rule: &Rule) -> Vec<Look> {
    let disk = counted(runs, rule);
    let mut minutes: BTreeMap<u64, Vec<(&str, Minute)>> = BTreeMap::new();
    for r in runs {
        for m in r.minutes.iter().flatten() {
            minutes.entry(m.at).or_default().push((&r.job, *m));
        }
    }
    // the disk jobs that run at a minute are carried from minute to minute, so each run enters once and leaves once:
    // the hub computes this on its store's writer
    let mut by_from: Vec<usize> = (0..disk.len()).collect();
    by_from.sort_by_key(|i| disk[*i].from);
    let mut next = by_from.into_iter().peekable();
    let mut running: BTreeSet<usize> = BTreeSet::new();
    minutes
        .into_iter()
        .map(|(at, of)| {
            while let Some(i) = next.next_if(|i| disk[*i].from < at) {
                running.insert(i);
            }
            running.retain(|i| disk[*i].run.end() >= at);
            let here: Vec<&Counted> = running.iter().map(|i| &disk[*i]).collect();
            look(at, &of, &here, rule)
        })
        .collect()
}

fn look(at: u64, of: &[(&str, Minute)], here: &[&Counted<'_>], rule: &Rule) -> Look {
    let share = |m: &Minute| m.wait_ms as f64 / m.ms.max(1) as f64;
    let minute = |job: &str| of.iter().find(|(j, _)| *j == job).map(|(_, m)| m);
    // a run that has minutes may lack this one: the runner saw it later than it started, or its count was full
    let missing = here.iter().any(|c| minute(&c.run.job).is_none());
    let moved: u64 = of.iter().map(|(_, m)| m.read_mib + m.written_mib).sum();
    let machine = of.iter().map(|(_, m)| m.machine_mib).max().unwrap_or(0);
    let skip = if of.iter().any(|(_, m)| m.by_hand) {
        Some(Skip::ByHand)
    } else if of.iter().any(|(_, m)| m.frozen) {
        Some(Skip::Frozen)
    } else if missing {
        Some(Skip::Missing)
    } else if of.iter().any(|(_, m)| m.gap()) {
        Some(Skip::Gap)
    } else if here.iter().any(|c| c.run.started + LOOK_S > at) {
        Some(Skip::Young)
    } else if machine.saturating_sub(moved) as f64 > rule.others * machine as f64 {
        Some(Skip::Others)
    } else {
        None
    };
    let first = here
        .iter()
        .min_by_key(|c| (c.run.priority, c.run.started))
        .and_then(|c| Some((c.run.job.clone(), share(minute(&c.run.job)?))));
    Look {
        at,
        running: here.len() as u32,
        waiting: here
            .iter()
            .filter_map(|c| minute(&c.run.job))
            .map(share)
            .sum(),
        queued: false,
        skip,
        first,
    }
}

/// Marks each look of LOOKS in which a disk job waited for a place: WAITED are those times, from and to in seconds since
/// the epoch (to `u64::MAX`: it waits now).
pub fn mark_waited(looks: &mut [Look], waited: &[(u64, u64)]) {
    for l in looks {
        let began = l.at.saturating_sub(LOOK_S);
        l.queued = waited.iter().any(|(from, to)| *from < l.at && *to > began);
    }
}

/// The limit that a machine has now: what the rule learned from its runs and the times that a disk job waited there.
pub fn learned(runs: &[Run], waited: &[(u64, u64)], rule: &Rule) -> u32 {
    let mut looks = looks(runs, rule);
    mark_waited(&mut looks, waited);
    let last = limits(&looks, rule).last().map(|s| s.1);
    last.unwrap_or(rule.start.max(rule.floor))
}

/// What the rule learned from LOOKS: the limit after each look that changed it, the start value first at time 0.
pub fn limits(looks: &[Look], rule: &Rule) -> Vec<(u64, u32)> {
    let mut st = State::start(rule);
    let mut out = vec![(0, st.limit)];
    for l in looks {
        let next = st.after(l, rule);
        if next.limit != st.limit {
            out.push((l.at, next.limit));
        }
        st = next;
    }
    out
}

/// What the rule would have done at each start of a disk job in RUNS, the oldest first. It knows at a start only the looks
/// that ended before it.
pub fn shadows(runs: &[Run], looks: &[Look], rule: &Rule) -> Vec<Shadow> {
    let disk = counted(runs, rule);
    let mut starts: Vec<&Run> = runs.iter().filter(|r| r.disk_job).collect();
    starts.sort_by_key(|r| r.started);
    let mut looks = looks.iter().peekable();
    let mut st = State::start(rule);
    // the protected job and how much it waited, and whether the last look was in a time that the user made by hand
    let mut first: Option<(String, f64)> = None;
    let mut hand_until = 0;
    let mut begun: BTreeSet<&str> = BTreeSet::new();
    let mut out = vec![];
    for run in starts {
        while let Some(l) = looks.next_if(|l| l.at <= run.started) {
            st = st.after(l, rule);
            let was = first.take().map(|(job, _)| job);
            first = l.first.clone().filter(|(job, share)| {
                let level = if was.as_ref() == Some(job) {
                    rule.calm
                } else {
                    rule.suffers
                };
                *share > level
            });
            if l.skip == Some(Skip::ByHand) {
                hand_until = l.at + LOOK_S;
            }
        }
        // a job of the same second that came before it in the list runs already
        let runs_at = |c: &&Counted| {
            c.run.job != run.job
                && c.run.end() > run.started
                && (c.from < run.started
                    || (c.from == run.started && begun.contains(c.run.job.as_str())))
        };
        let beside_it: Vec<&Counted> = disk.iter().filter(runs_at).collect();
        let beside = beside_it.len() as u32;
        let suffers = first.as_ref().filter(|(job, _)| {
            disk.iter()
                .any(|c| c.run.job == *job && c.run.end() > run.started)
        });
        let would = if beside >= st.limit {
            Would::Full {
                running: beside,
                limit: st.limit,
            }
        } else if let Some((_, share)) = suffers {
            Would::Protect { share: *share }
        } else {
            Would::Start
        };
        begun.insert(&run.job);
        out.push(Shadow {
            job: run.job.clone(),
            at: run.started,
            beside,
            limit: st.limit,
            would,
            by_hand: run.by_hand || run.started < hand_until,
            facts: run.has_facts() && beside_it.iter().all(|c| c.run.has_facts()),
        });
    }
    out
}

#[cfg(test)]
mod tests;
