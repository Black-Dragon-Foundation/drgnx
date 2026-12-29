//! The report of the recorded runs of one machine, in plain words (`drgnx jobs disk`).

use super::replay::Curve;
use super::windows::Machine;
use super::{
    LIMIT_WINDOW_S, Limit, Look, Missing, Rule, Run, Shadow, Skip, Would, limits, looks,
    mark_waited, replay, shadows,
};
use crate::control::DiskFreeze;
use std::collections::{BTreeMap, BTreeSet};

/// The time that a report is about.
pub struct Span<'a> {
    /// Its end, in seconds since the epoch, and its length in days.
    pub now: u64,
    pub days: u64,
    /// The local calendar day of a time (seconds since the epoch), as a number that no other day has.
    pub day_of: &'a dyn Fn(u64) -> i64,
}

/// What the hub does with the limit on the machine of a report.
#[derive(Clone, Copy, Default)]
pub struct Acting<'a> {
    /// The times that a disk job waited for a place there ([`mark_waited`]).
    pub waited: &'a [(u64, u64)],
    /// The number that the hub applies now; none: the limit is switched off, or the hub knows nothing of the machine.
    pub limit: Option<u32>,
}

/// The report of machine MACHINE, whose runs of the time SPAN are RUNS.
pub fn report(
    machine: &str,
    runs: &[Run],
    span: &Span<'_>,
    acting: &Acting<'_>,
    rule: &Rule,
) -> Vec<String> {
    let (now, days) = (span.now, span.days);
    let disk = runs.iter().filter(|r| r.disk_job).count();
    let by_hand = runs.iter().filter(|r| r.by_hand).count();
    let late = runs.iter().filter(|r| r.late).count();
    let acts = match acting.limit {
        Some(n) => format!(
            "The limit acts: the hub starts a disk job there only while under {n} disk jobs of its priority or higher run \
             there or wait for a place (learned over the last {} days; \
             `jobs.sizing.control.<kind>.disk-limit = false` switches it off).",
            LIMIT_WINDOW_S / 86_400
        ),
        None => "The limit does not act here: no job waits for it.".into(),
    };
    let mut out = vec![format!(
        "{machine}, the last {days} days: {} runs, {disk} of them disk jobs. {acts}",
        runs.len()
    )];
    let kept_days = LIMIT_WINDOW_S / 86_400;
    if days > kept_days {
        out.push(format!(
            "  the times that a disk job waited are kept for the last {kept_days} days only: in the days before, the learned \
             number and the replay see no job that waited, so they can differ from the number that acts."
        ));
    }
    missing(&mut out, runs);
    if late > 0 {
        out.push(format!(
            "  start heard of late: {late} runs (the link was lost when they started). The hub called them a disk job or not \
             at that later time."
        ));
    }
    if by_hand > 0 {
        out.push(format!(
            "  paused by hand: {by_hand} runs. They count in no figure below."
        ));
    }
    full_disk(&mut out, runs, span);
    if disk == 0 {
        out.push("  no disk job ran: there is nothing to say yet.".into());
        return out;
    }
    let mut looks = looks(runs, rule);
    mark_waited(&mut looks, acting.waited);
    learned(&mut out, &looks, now, rule);
    starts(&mut out, &shadows(runs, &looks, rule), &looks, span, rule);
    curve(&mut out, &looks);
    replays(&mut out, runs, &looks, rule);
    out
}

/// The runs whose facts are missing, with a count for each reason.
fn missing(out: &mut Vec<String>, runs: &[Run]) {
    let why: Vec<Missing> = runs.iter().filter_map(Run::missing).collect();
    if why.is_empty() {
        return;
    }
    out.push(format!(
        "  facts missing: {} runs that ended. Their times are known, their waiting for the disk is not, and no minute \
         beside them teaches.",
        why.len()
    ));
    for (reason, words) in [
        (
            Missing::LinkBroke,
            "the link to the hub broke while they ran (a restart or an install of the hub, a sleep of its machine), or their \
             runner read too late",
        ),
        (
            Missing::NotMeasured,
            "their runner measured no minutes (the pressure triggers of this machine are not armed, or the runner has another \
             version)",
        ),
        (
            Missing::NotCovered,
            "their minutes do not cover their time (for example, the machine slept)",
        ),
        (
            Missing::NoFigures,
            "there is no figure of them (killed or lost with their runner, an end that the hub did not hear, or a runner that \
             measured no minutes of a job that moved nothing)",
        ),
    ] {
        let n = why.iter().filter(|w| **w == reason).count();
        if n > 0 {
            out.push(format!("    {n} because {words}."));
        }
    }
}

/// How often the pause for a full disk would start to hold by today's rule and by one that lets three windows be calm.
fn full_disk(out: &mut Vec<String>, runs: &[Run], span: &Span<'_>) {
    let machine = Machine::of(runs);
    let n = machine.count();
    // a minute is named by its end: the one that ends at midnight is of the day before
    let days: BTreeSet<i64> = machine
        .minutes()
        .map(|at| (span.day_of)(at.saturating_sub(1)))
        .collect();
    if days.is_empty() {
        out.push("  a full disk: no window of the pressure was recorded.".into());
        return;
    }
    let rule = DiskFreeze::default();
    let last = rule.windows as usize;
    out.push(format!(
        "  a full disk ({:.0} % or more in a window of 2 s, with two or more jobs that run and no user at the machine): {} full \
         windows on {} recorded days.",
        rule.over,
        n.full,
        days.len()
    ));
    for (need, name) in [(last, "today's rule"), (12, "not in use")] {
        let held = machine.held(need, last);
        out.push(format!(
            "    {need} of the last {last} windows ({name}): it would start to hold {} times, {:.1} a day, and hold in {} \
             full windows.",
            held.starts,
            held.starts as f64 / days.len() as f64,
            held.full
        ));
    }
    out.push(
        "    A start is not a pause: a rule can hold and find no job to pause. The second rule can show fewer starts and still act \
         more, because it holds on where the first one starts again: read the full windows too. They are no exact comparison: \
         a real pause by today's rule changes the windows after it."
            .into(),
    );
    if n.paused > 0 {
        out.push(format!(
            "    left out: {} windows (a job was paused in them, or the runner had just begun to record).",
            n.paused
        ));
    }
    for (minutes, words) in [
        (
            n.too_many,
            "more windows closed than the record has a place for",
        ),
        (n.unlike, "the jobs do not say the same windows"),
    ] {
        if minutes > 0 {
            out.push(format!("    left out: {minutes} minutes ({words})."));
        }
    }
}

/// The learned number, how it moved, and the minutes that taught nothing.
fn learned(out: &mut Vec<String>, looks: &[Look], now: u64, rule: &Rule) {
    let steps = limits(looks, rule);
    let limit = steps.last().map_or(rule.start, |s| s.1);
    let all = || steps.iter().map(|s| s.1);
    let moved = match steps.len() - 1 {
        0 => "it never moved".to_string(),
        n => format!(
            "it moved {n} times, between {} and {}, the last time {:.1} hours ago",
            all().min().unwrap_or(limit),
            all().max().unwrap_or(limit),
            steps
                .last()
                .map_or(0.0, |s| now.saturating_sub(s.0) as f64 / 3600.0)
        ),
    };
    out.push(format!(
        "  the learned number: {limit} disk jobs at one time (start value {}; {moved}). It is never under {}: with fewer at \
         one time the jobs take longer in all.",
        rule.start, rule.floor
    ));
    let count = |s: Option<Skip>| looks.iter().filter(|l| l.skip == s).count();
    let mut why = vec![];
    for (skip, words) in [
        (Skip::ByHand, "a job was paused by hand"),
        (Skip::Frozen, "a job was frozen"),
        (Skip::Missing, "the facts of a disk job are missing"),
        (Skip::Gap, "the minutes before were not measured"),
        (Skip::Young, "a disk job was in its first minute"),
        (Skip::Others, "other programs used the disk"),
    ] {
        let n = count(Some(skip));
        if n > 0 {
            why.push(format!("{n} because {words}"));
        }
    }
    out.push(format!(
        "  minutes measured: {}, of which {} can teach{}{}.",
        looks.len(),
        count(None),
        if why.is_empty() { "" } else { "; left out: " },
        why.join(", ")
    ));
}

/// How often the rule would have let a disk job wait, and whether the load was enough.
fn starts(out: &mut Vec<String>, all: &[Shadow], looks: &[Look], span: &Span<'_>, rule: &Rule) {
    let of: Vec<&Shadow> = all.iter().filter(|s| !s.by_hand).collect();
    let full = |s: &&&Shadow| matches!(s.would, Would::Full { .. });
    let protect = |s: &&&Shadow| matches!(s.would, Would::Protect { .. });
    let (full, protect) = (
        of.iter().filter(full).count(),
        of.iter().filter(protect).count(),
    );
    out.push(format!(
        "  by the rule alone, {} of {} disk jobs would have waited at their start: {full} because the number was reached, \
         {protect} because the most urgent job waited for the disk.",
        full + protect,
        of.len()
    ));
    let loaded = loaded_days(&of, looks, span, rule);
    let (needed, days) = (rule.days_needed, span.days);
    let taught = looks.iter().filter(|l| teaches(l, since(span))).count();
    out.push(if loaded >= needed {
        format!(
            "  load: enough, {loaded} days with enough load in the last {days} days, and the figures need {needed}. \
             They stand on {taught} minutes that taught."
        )
    } else {
        format!(
            "  load: TOO LITTLE, {loaded} of {needed} days with enough load in the last {days} days. Do not decide from \
             these figures, which stand on {taught} minutes that taught; the recording goes on. A day counts when {} or more disk jobs started beside three or more others, \
             all with their facts, and a minute of it can teach.",
            rule.day_starts
        )
    });
}

/// The first second of SPAN.
fn since(span: &Span<'_>) -> u64 {
    span.now.saturating_sub(span.days * 24 * 3600)
}

/// Whether look L, after SINCE, taught what disk jobs do: none left it out, and one ran.
fn teaches(l: &Look, since: u64) -> bool {
    l.skip.is_none() && l.running > 0 && l.at > since
}

/// How many days of SPAN had enough load that was measured. A start counts on the day in which it was, also when the job, or
/// one beside it, ran over midnight; one without all facts counts nowhere, as nothing is learned from it.
fn loaded_days(starts: &[&Shadow], looks: &[Look], span: &Span<'_>, rule: &Rule) -> usize {
    let since = since(span);
    let mut days: BTreeMap<i64, usize> = BTreeMap::new();
    let counts = |s: &&&Shadow| s.beside >= 3 && s.facts && s.at >= since;
    for s in starts.iter().filter(counts) {
        *days.entry((span.day_of)(s.at)).or_default() += 1;
    }
    // a minute is named by its end: the one that ends at midnight is of the day before
    let taught: BTreeSet<i64> = looks
        .iter()
        .filter(|l| teaches(l, since))
        .map(|l| (span.day_of)(l.at - 1))
        .collect();
    days.iter()
        .filter(|(day, n)| **n >= rule.day_starts && taught.contains(*day))
        .count()
}

/// What the disk jobs did together, from the minutes that can teach.
fn curve(out: &mut Vec<String>, looks: &[Look]) {
    for (n, waiting) in Curve::of(looks).points() {
        let minutes = looks
            .iter()
            .filter(|l| l.skip.is_none() && l.running == n)
            .count();
        out.push(format!(
            "  {n} together ({minutes} minutes): {waiting:.1} of them only waited, so they did the work of {:.1}.",
            f64::from(n) - waiting
        ));
    }
}

/// The same jobs again with other limits.
fn replays(out: &mut Vec<String>, runs: &[Run], looks: &[Look], rule: &Rule) {
    let of = |limit| replay(runs, looks, limit, rule);
    let Some(none) = of(Limit::None) else {
        out.push("  replay: no disk job has its facts yet.".into());
        return;
    };
    out.push(format!(
        "  replay of {} disk jobs, the wait for a place included (mean; 90 % are under):",
        none.jobs
    ));
    let mut say = |name: String, t: super::Times| {
        out.push(format!(
            "    {name}: {:.0} s ({:+.0} %); {:.0} s",
            t.mean_s,
            (t.mean_s / none.mean_s - 1.0) * 100.0,
            t.p90_s
        ));
    };
    say("no limit".into(), none);
    if let Some(t) = of(Limit::Learned) {
        say("the learned number".into(), t);
    }
    for n in 1..=6 {
        if let Some(t) = of(Limit::Fixed(n)) {
            say(format!("always {n}"), t);
        }
    }
}
