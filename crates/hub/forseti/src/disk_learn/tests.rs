//! The disk's learned limit over recorded facts. test-pattern: [D] pure, made runs and looks; proptest where a rule holds
//! for each curve.

use super::*;
use proptest::prelude::*;

/// A whole minute that ends at AT, of a job that waited WAIT % of it and moved 100 MiB; nothing else used the disk.
fn minute(at: u64, wait: u64) -> Minute {
    Minute {
        at,
        ms: 60_000,
        wait_ms: wait * 600,
        read_mib: 50,
        written_mib: 50,
        machine_mib: 100,
        ..Minute::default()
    }
}

/// Disk job JOB from minute FROM to minute TO, which waited WAIT % of each.
fn run(job: &str, from: u64, to: u64, wait: u64) -> Run {
    Run {
        job: job.into(),
        priority: 3,
        started: from * 60,
        ended: Some(to * 60),
        disk_job: true,
        io_mib: Some((2000, 2000)),
        minutes: Some((from + 1..=to).map(|m| minute(m * 60, wait)).collect()),
        ..Run::default()
    }
}

/// A look with RUNNING disk jobs of which WAITING only wait.
fn seen(running: u32, waiting: f64) -> Look {
    Look {
        at: 60,
        running,
        waiting,
        queued: true,
        skip: None,
        first: None,
    }
}

// [D] pure: the upper quartile of the last ten runs says it, an older run does not count, and a new key is a disk job
#[test]
fn the_last_runs_of_a_key_say_whether_it_is_a_disk_job() {
    let r = Rule::default();
    assert!(is_disk_job(&[], &r), "a new key");
    assert!(!is_disk_job(&[5, 5, 5, 4000], &r), "one of four");
    assert!(is_disk_job(&[5, 5, 4000, 4000], &r), "two of four");
    let mut old = vec![9000; 20];
    old.extend([1; 10]);
    assert!(!is_disk_job(&old, &r), "the last ten were light");
}

// [D] pure: a run whose runner started again lacks its first minutes, so its facts are missing; one that is longer than its
// list has them
#[test]
fn minutes_that_do_not_cover_the_run_are_missing_facts() {
    let whole = run("j", 0, 20, 10);
    assert!(whole.has_facts());
    let mut late = whole.clone();
    late.minutes.as_mut().unwrap().drain(..10);
    assert!(!late.has_facts(), "ten of twenty minutes");
    // the first read after the restart has all the time before in one minute
    late.minutes.as_mut().unwrap()[0].ms = 11 * 60_000;
    assert!(!late.has_facts(), "eleven minutes in one are not measured");
    let mut none = whole;
    none.minutes = None;
    assert!(!none.has_facts());
    let mut long = run("j", 0, MAX_MINUTES as u64 + 100, 10);
    long.minutes.as_mut().unwrap().truncate(MAX_MINUTES);
    assert!(long.has_facts());
}

// [D] pure: a minute is a short list on the wire and in the table, and comes back whole
#[test]
fn a_minute_is_a_list_of_numbers() {
    let m = Minute {
        frozen: true,
        ..minute(120, 50)
    };
    let text = serde_json::to_string(&m).unwrap();
    assert_eq!(text, "[120,60000,30000,50,50,100,1,0,0]");
    assert_eq!(serde_json::from_str::<Minute>(&text).unwrap(), m);
}

proptest! {
    // [D] on a disk that takes KNEE jobs well and lets each more only wait, the limit comes to the knee from both sides and
    // stays within one of it; a knee under the floor gives the floor
    #[test]
    fn the_limit_finds_the_knee_and_stays_there(knee in 1u32..9, start in 1u32..15) {
        let rule = Rule { start, ..Rule::default() };
        let best = knee.max(rule.floor);
        let mut st = State::start(&rule);
        for i in 0..200 {
            let n = st.limit;
            let waiting = f64::from(n) * 0.05 + f64::from(n.saturating_sub(knee));
            st = st.after(&seen(n, waiting), &rule);
            if i > 60 {
                prop_assert!(st.limit.abs_diff(best) <= 1, "{} for {knee}", st.limit);
            }
        }
    }

    // [D] pure: no looks, however bad the disk, take the limit under the floor
    #[test]
    fn the_limit_is_never_under_the_floor(
        floor in 1u32..6,
        start in 1u32..10,
        seen_now in prop::collection::vec((1u32..12, 0.0f64..12.0, any::<bool>()), 0..200),
    ) {
        let rule = Rule { floor, start, ..Rule::default() };
        let mut st = State::start(&rule);
        for (running, waiting, queued) in seen_now {
            prop_assert!(st.limit >= floor, "{}", st.limit);
            st = st.after(&Look { queued, ..seen(running, waiting) }, &rule);
        }
        prop_assert!(st.limit >= floor, "{}", st.limit);
    }

    // [D] a decision reads only what was known at its time: with every later fact of every job gone, it is the same
    #[test]
    fn a_decision_knows_nothing_of_what_came_later(
        jobs in prop::collection::vec((0u64..40, 1u64..12, 0u64..100, any::<bool>()), 1..25),
        cut in 1u64..45,
    ) {
        let rule = Rule::default();
        let runs: Vec<Run> = jobs
            .iter()
            .enumerate()
            .map(|(i, (from, long, wait, disk))| Run {
                disk_job: *disk,
                ..run(&format!("j{i}"), *from, from + long, *wait)
            })
            .collect();
        let known: Vec<Run> = runs
            .iter()
            .filter(|r| r.started <= cut * 60)
            .cloned()
            .map(|mut r| {
                if r.ended.is_some_and(|e| e > cut * 60) {
                    r.ended = None;
                }
                r.minutes.iter_mut().for_each(|m| m.retain(|m| m.at <= cut * 60));
                r
            })
            .collect();
        let at_cut = |runs: &[Run]| -> Vec<Shadow> {
            let all = shadows(runs, &looks(runs, &rule), &rule);
            all.into_iter().filter(|s| s.at <= cut * 60).collect()
        };
        prop_assert_eq!(at_cut(&runs), at_cut(&known));
    }
}

// [D] pure: a look that is left out moves nothing, whatever it says, and one with more jobs than the limit never lowers it
#[test]
fn what_says_nothing_of_the_disk_teaches_nothing() {
    // a rule of its own: the figures below are of three jobs, whatever the lowest number is
    let rule = Rule {
        start: 3,
        floor: 3,
        ..Rule::default()
    };
    let start = State::start(&rule);
    for skip in [
        Skip::ByHand,
        Skip::Frozen,
        Skip::Missing,
        Skip::Gap,
        Skip::Young,
        Skip::Others,
    ] {
        let mut st = start;
        for _ in 0..10 {
            let l = Look {
                skip: Some(skip),
                ..seen(3, 3.0)
            };
            st = st.after(&l, &rule);
        }
        assert_eq!(st, start, "{skip:?}");
    }
    let mut st = start;
    for _ in 0..10 {
        st = st.after(&seen(6, 5.0), &rule);
    }
    assert_eq!(st.limit, 3, "six jobs that wait say nothing of three");
    for _ in 0..3 {
        st = st.after(&seen(4, 0.2), &rule);
    }
    assert_eq!(st.limit, 4, "four that do not wait do");
}

// [D] pure: each reason to leave a minute out is found in the facts
#[test]
fn a_minute_is_left_out_for_its_own_reason() {
    let rule = Rule::default();
    let skip_of = |runs: &[Run]| looks(runs, &rule).last().and_then(|l| l.skip);
    assert_eq!(skip_of(&[run("a", 0, 3, 10)]), None);
    assert_eq!(skip_of(&[run("a", 0, 1, 10)]), None, "a whole minute");
    let mut young = run("a", 0, 3, 10);
    young.started = 130;
    assert_eq!(skip_of(&[young]), Some(Skip::Young));
    type Change = fn(&mut Minute);
    let cases: [(Change, Skip); 4] = [
        (|m| m.ms = MOST_MS + 1, Skip::Gap),
        (|m| m.by_hand = true, Skip::ByHand),
        (|m| m.frozen = true, Skip::Frozen),
        (|m| m.machine_mib = 200, Skip::Others),
    ];
    for (change, want) in cases {
        let mut r = run("a", 0, 3, 10);
        r.minutes.iter_mut().flatten().for_each(change);
        assert_eq!(skip_of(&[r]), Some(want));
    }
    let mut lost = run("b", 0, 3, 10);
    lost.minutes = None;
    assert_eq!(skip_of(&[run("a", 0, 3, 10), lost]), Some(Skip::Missing));
}

// [D] pure: the fourth job beside three would wait with the reason, one that was called light counts once it has moved as
// much as a disk job, and the urgent job that waits too much is protected
#[test]
fn a_start_that_would_wait_says_why() {
    let rule = Rule {
        start: 3,
        floor: 3,
        ..Rule::default()
    };
    let of = |runs: &[Run]| shadows(runs, &looks(runs, &rule), &rule);
    let mut runs = vec![
        run("a", 0, 30, 30),
        run("b", 0, 30, 30),
        run("c", 1, 30, 30),
        run("d", 9, 30, 30),
    ];
    let all = of(&runs);
    let would: Vec<Would> = all.iter().map(|s| s.would).collect();
    let full = Would::Full {
        running: 3,
        limit: 3,
    };
    assert_eq!(would, [Would::Start, Would::Start, Would::Start, full]);
    // a light one moves 100 MiB a minute: 1000 after ten
    runs[0].disk_job = false;
    assert_eq!(of(&runs).last().unwrap().beside, 2, "after nine minutes");
    runs[3] = run("d", 10, 30, 30);
    let mut last = of(&runs);
    assert_eq!(last.pop().unwrap().beside, 2, "the tenth ends now");
    runs[3] = run("d", 11, 30, 30);
    assert_eq!(of(&runs).last().unwrap().beside, 3);

    let mut urgent = run("u", 0, 30, 60);
    urgent.priority = 1;
    let all = of(&[urgent, run("e", 5, 30, 10)]);
    assert_eq!(all[1].would, Would::Protect { share: 0.6 });
}

// [D] pure: the figures of a pause by the user count nowhere, and a run with no facts is told and never a silent gap
#[test]
fn the_report_tells_what_it_left_out() {
    let rule = Rule::default();
    let mut paused = run("p", 0, 5, 10);
    paused.by_hand = true;
    let mut lost = run("l", 2, 5, 10);
    lost.minutes = None;
    lost.io_mib = None;
    let runs = [run("a", 0, 5, 10), paused, lost];
    let span = Span {
        now: 600,
        days: 7,
        day_of: &|_| 1,
    };
    let text = report("r1", &runs, &span, &Acting::default(), &rule).join("\n");
    assert!(text.contains("facts missing: 1 runs"), "{text}");
    assert!(text.contains("paused by hand: 1 runs"), "{text}");
    assert!(text.contains("because the facts of a disk job"), "{text}");
    assert!(text.contains("of 2 disk jobs would have waited"), "{text}");
    assert!(text.contains("TOO LITTLE"), "{text}");
    assert!(text.contains("replay of 1 disk jobs"), "{text}");
}

// [D] pure: each run without facts is counted under its own reason, as far as its row says it
#[test]
fn the_report_says_why_facts_are_missing() {
    let whole = run("a", 0, 20, 10);
    let mut broke = whole.clone();
    broke.minutes.as_mut().unwrap().drain(..10);
    broke.minutes.as_mut().unwrap()[0].ms = 11 * 60_000;
    let mut unarmed = whole.clone();
    unarmed.minutes = None;
    let mut lost = unarmed.clone();
    lost.io_mib = None;
    let mut slept = whole.clone();
    slept.minutes.as_mut().unwrap().drain(5..15);
    let mut runs_now = lost.clone();
    runs_now.ended = None;
    let why = |r: &Run| r.missing();
    assert_eq!(why(&whole), None);
    assert_eq!(why(&runs_now), None);
    assert_eq!(why(&broke), Some(Missing::LinkBroke));
    assert_eq!(why(&unarmed), Some(Missing::NotMeasured));
    assert_eq!(why(&lost), Some(Missing::NoFigures));
    assert_eq!(why(&slept), Some(Missing::NotCovered));
    let runs = [whole, broke, unarmed.clone(), unarmed, lost, slept];
    let span = Span {
        now: 1500,
        days: 7,
        day_of: &|_| 1,
    };
    let text = report("r1", &runs, &span, &Acting::default(), &Rule::default()).join("\n");
    for line in [
        "facts missing: 5 runs",
        "1 because the link to the hub broke",
        "2 because their runner measured no minutes",
        "1 because there is no figure of them",
        "1 because their minutes do not cover their time",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
}

// [D] pure: the report says how often each of the two rules would start to hold and how much that is a day, each minute of the
// machine once for all its jobs, and what it left out; also where no disk job ran
#[test]
fn the_report_compares_two_rules_for_a_full_disk() {
    use crate::control::{DiskWindow, WINDOW_MS};
    let mut windows = Windows::default();
    let all = [
        (DiskWindow::Paused, 1),
        (DiskWindow::Full, 9),
        (DiskWindow::Calm, 1),
    ];
    for (w, n) in all.into_iter().chain([(DiskWindow::Full, 9)]) {
        (0..n).for_each(|_| windows.push(w, WINDOW_MS));
    }
    let mut a = run("a", 0, 5, 10);
    a.disk_job = false;
    let day = |at: u64| i64::from(at >= 180);
    let span = Span {
        now: 600,
        days: 7,
        day_of: &day,
    };
    let text =
        |runs: &[Run]| report("r1", runs, &span, &Acting::default(), &Rule::default()).join("\n");
    let none = text(std::slice::from_ref(&a));
    assert!(
        none.contains("no window of the pressure was recorded"),
        "{none}"
    );
    for i in [0, 3] {
        a.minutes.as_mut().unwrap()[i].windows = windows;
    }
    let mut b = a.clone();
    b.job = "b".into();
    let text = text(&[a, b]);
    for line in [
        "with two or more jobs that run and no user at the machine): 36 full windows on 2 recorded days",
        "15 of the last 15 windows (today's rule): it would start to hold 0 times, 0.0 a day, and hold in 0 full",
        "12 of the last 15 windows (not in use): it would start to hold 2 times, 1.0 a day, and hold in 14 full",
        "A start is not a pause",
        "can show fewer starts and still act more",
        "left out: 2 windows (a job was paused in them",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
}

// [D] pure: the load line says on how many minutes the figures stand: those that can teach and in which a disk job ran
#[test]
fn the_load_line_says_how_many_minutes_taught() {
    let one = [run("a", 0, 20, 10)];
    let line = load(&one, 30, 0);
    assert!(line.contains("stand on 20 minutes that taught"), "{line}");
    let mut paused = one;
    paused[0].by_hand = true;
    paused[0]
        .minutes
        .as_mut()
        .unwrap()
        .iter_mut()
        .for_each(|m| m.by_hand = true);
    let line = load(&paused, 30, 0);
    assert!(line.contains("stand on 0 minutes that taught"), "{line}");
}

const DAY: u64 = 24 * 60;

/// The runs of a day whose midnight is minute MIDNIGHT: three jobs from one hour before it to one hour after it, and STARTS
/// jobs beside them, the first at minute FIRST and one each minute.
fn crowd(midnight: u64, first: u64, starts: u64) -> Vec<Run> {
    let long = (0..3).map(|i| {
        run(
            &format!("h{midnight}-{i}"),
            midnight - 60,
            midnight + 60,
            10,
        )
    });
    let short = (first..first + starts).map(|m| run(&format!("s{m}"), m, midnight + 60, 10));
    long.chain(short).collect()
}

/// The load line of RUNS at the minute NOW, for 30 days, with a day border at BORDER minutes after midnight UTC.
fn load(runs: &[Run], now: u64, border: u64) -> String {
    let span = Span {
        now: now * 60,
        days: 30,
        day_of: &|s| ((s / 60 + DAY - border) / DAY) as i64,
    };
    let lines = report("r1", runs, &span, &Acting::default(), &Rule::default());
    lines.into_iter().find(|l| l.contains("load:")).unwrap()
}

// [D] pure: a start counts on its own local day, though it and the jobs beside it run over midnight; five split by
// midnight make no day, and the same five are one day where the border is another
#[test]
fn a_run_over_midnight_counts_on_the_day_of_its_start() {
    let midnight = 10 * DAY;
    let before = crowd(midnight, midnight - 5, 5);
    assert!(load(&before, midnight + 90, 0).contains("1 of 7 days"));
    let after = crowd(midnight, midnight, 5);
    assert!(load(&after, midnight + 90, 0).contains("1 of 7 days"));
    let split = crowd(midnight, midnight - 2, 5);
    assert!(load(&split, midnight + 90, 0).contains("0 of 7 days"));
    assert!(load(&split, midnight + 90, 120).contains("1 of 7 days"));
    let both = crowd(midnight, midnight - 5, 10);
    assert!(load(&both, midnight + 90, 0).contains("2 of 7 days"));
}

// [D] pure: load that nobody measured is no load. A start whose own facts, or those of a job beside it, are missing counts
// on no day, and a day in which no minute can teach does not count either
#[test]
fn a_day_without_facts_is_no_day_with_enough_load() {
    let noon = 10 * DAY + DAY / 2;
    let line = |change: &dyn Fn(usize, &mut Run)| {
        let mut runs = crowd(noon, noon, 5);
        runs.iter_mut().enumerate().for_each(|(i, r)| change(i, r));
        load(&runs, noon + 90, 0)
    };
    assert!(line(&|_, _| ()).contains("1 of 7 days"));
    let gone = |r: &mut Run| {
        r.minutes = None;
        r.io_mib = None;
    };
    // crowd: three long ones, then the five starts
    assert!(
        line(&|i, r| if i == 4 {
            gone(r)
        })
        .contains("0 of 7 days"),
        "one of the five"
    );
    assert!(
        line(&|i, r| if i == 0 {
            gone(r)
        })
        .contains("0 of 7 days"),
        "one beside them"
    );
    assert!(
        line(&|_, r| gone(r)).contains("0 of 7 days"),
        "none has facts"
    );
    let others = |_: usize, r: &mut Run| {
        r.minutes
            .iter_mut()
            .flatten()
            .for_each(|m| m.machine_mib = 9000)
    };
    assert!(line(&others).contains("0 of 7 days"), "no minute can teach");
}

// [D] pure: seven days with enough load are enough, with quiet days between them; a day older than the time asked for
// counts no more, and the report then says how many there are
#[test]
fn seven_days_with_enough_load_are_needed_within_the_time() {
    let days = |n: u64| -> Vec<Run> {
        let noon = |i: u64| (10 + i * 3) * DAY + DAY / 2;
        (0..n).flat_map(|i| crowd(noon(i), noon(i), 5)).collect()
    };
    let now = 30 * DAY;
    let five = load(&days(5), now, 0);
    assert!(
        five.contains("TOO LITTLE, 5 of 7 days with enough load in the last 30 days"),
        "{five}"
    );
    let seven = days(7);
    assert!(load(&seven, now, 0).contains("load: enough, 7 days"));
    // day 10 is older than 30 days on day 41
    let late = load(&seven, 41 * DAY, 0);
    assert!(late.contains("TOO LITTLE, 6 of 7 days"), "{late}");
}

// [D] pure: with no wait, a replay with no limit gives the times of the week; jobs that all come together and do not hinder
// each other only lose by a limit; and when more than two only wait, a limit of two makes the mean shorter
#[test]
fn a_replay_gives_the_time_with_the_wait_for_a_place() {
    let rule = Rule::default();
    let mean = |runs: &[Run], limit| {
        let t = replay(runs, &looks(runs, &rule), limit, &rule).unwrap();
        t.mean_s.round()
    };
    let calm: Vec<Run> = (0..4).map(|i| run(&format!("c{i}"), 0, 10, 0)).collect();
    assert_eq!(mean(&calm, Limit::None), 600.0);
    assert_eq!(mean(&calm, Limit::Fixed(1)), 1500.0, "one after the other");

    // four together do the work of one, two alone do the work of two
    let mut slow: Vec<Run> = (0..4).map(|i| run(&format!("s{i}"), 0, 40, 75)).collect();
    slow.push(run("x", 50, 60, 0));
    slow.push(run("y", 50, 60, 0));
    assert!(
        mean(&slow, Limit::Fixed(2)) < mean(&slow, Limit::None),
        "two at a time are faster"
    );
}

// [D] pure: a job that waited for a place lets the number go up, and only in the minutes of its waiting; a machine with
// no facts has the start value
#[test]
fn a_job_that_waited_lets_the_number_go_up() {
    let rule = Rule::default();
    let n = rule.start.max(rule.floor);
    assert_eq!(learned(&[], &[], &rule), n, "no facts");
    let runs: Vec<Run> = (0..n).map(|i| run(&format!("j{i}"), 0, 30, 5)).collect();
    assert_eq!(learned(&runs, &[], &rule), n, "nothing waited");
    // the minutes that end at 120, 180 and 240 s had a job that waited
    assert_eq!(learned(&runs, &[(90, 200)], &rule), n + 1);
    assert_eq!(learned(&runs, &[(90, 100)], &rule), n, "one minute only");
    let mut looks = looks(&runs, &rule);
    mark_waited(&mut looks, &[(90, u64::MAX)]);
    let queued: Vec<u64> = looks.iter().filter(|l| l.queued).map(|l| l.at).collect();
    assert_eq!(queued.first(), Some(&120));
    assert_eq!(queued.last(), Some(&1800));
}

// [D] pure: the report says whether the limit acts, with its number
#[test]
fn the_report_says_if_the_limit_acts() {
    let span = |days| Span {
        now: 600,
        days,
        day_of: &|_| 1,
    };
    let report_of = |limit, days| {
        let acting = Acting { waited: &[], limit };
        report("r1", &[], &span(days), &acting, &Rule::default()).join("\n")
    };
    let text = |limit| report_of(limit, 7);
    assert!(
        text(Some(4)).contains("only while under 4 disk jobs of its priority or higher"),
        "{}",
        text(Some(4))
    );
    assert!(text(None).contains("does not act"), "{}", text(None));
    // the times of waiting go back as far as the number reads, and a longer report says so
    assert!(text(Some(4)).contains("kept for the last 2 days only"));
    assert!(!report_of(Some(4), 2).contains("kept for the last"));
}
