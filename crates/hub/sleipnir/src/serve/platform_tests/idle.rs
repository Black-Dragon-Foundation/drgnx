//! The runner's idle minute (runners repair, batch 8; the rule: events, not timers). An idle runner wakes only at the
//! deadlines the ALLOWED table names; a deadline that an event can replace is DEBT, with its owner and a check that the
//! debt is still owed.
//!
//! test-pattern: [D] `serve` driven by hand on `stund::Manual`; the loop's wait is `next_wait`.

use super::*;
use forseti::attempt::Phase;

/// What may wake an idle runner in a minute (a protocol's own period: no event can replace it).
const ALLOWED: [(&str, u32); 1] = [("ping", 6)];

/// The plan file and batch that turn the beats that can be events into events.
const BATCH_8B: &str = "2026-12-15-runners-repair.md batch 8b";
/// The plan file that owns the folder watch.
const WATCH_OWNER: &str = "2026-12-15-file-watch-owner.md";

/// Makes a runner (a hello done, the link up, nothing else) in which the beat of a DEBT row stands.
type Beating = fn(&saman::Blocking, &Path) -> Serve<Out>;

/// A runner with its hello done.
fn idle(b: &saman::Blocking, d: &Path) -> Serve<Out> {
    let (mut s, out, _, _) = serve(b, d);
    hello(b, &mut s);
    out.take();
    s
}

fn key() -> (String, u32) {
    ("j1".to_string(), 1)
}

/// What wakes an idle runner today for want of an event source: its site (a `// timer:` comment in `wait.rs`), the
/// plan that removes it, and a runner in which it beats. `a_debt_row_still_beats` checks each: when a row stops
/// beating (its fix landed), the row must go.
const DEBT: [(&str, &str, Beating); 5] = [
    ("retest: a failed end is tried again", BATCH_8B, |b, d| {
        let mut s = idle(b, d);
        let at = stund::Instant::now();
        s.retest
            .insert(key(), stund::Deadline::after(at, Duration::from_secs(1)));
        s
    }),
    ("owed attach: an unanswered attach", BATCH_8B, |b, d| {
        let mut s = idle(b, d);
        s.owed_attach.insert(key(), (jr(), 0));
        s
    }),
    ("telemetry: the sampler's push", BATCH_8B, |b, d| {
        let mut s = idle(b, d);
        s.telemetry = Some(std::sync::mpsc::channel().0);
        s
    }),
    ("watchdog: its files are read", BATCH_8B, |b, d| {
        let mut s = idle(b, d);
        std::sync::Arc::make_mut(&mut s.cfg).watchdog = Some(d.join("watchdog"));
        s
    }),
    (
        "no folder watch with a live attempt",
        WATCH_OWNER,
        |b, d| {
            let (mut s, _, calls, _) = running_j1(b, d);
            saman::lock(&calls).psi_trigger = true;
            s.ready_due = false;
            s.watch = None;
            s
        },
    ),
];

/// The wakes of one idle minute of S (a hello done, no attempt, the link up): the loop waits `next_wait`, the clock
/// moves by it, one frame is read (the link stays up), then a tick.
fn wakes_in_a_minute(b: &saman::Blocking, s: &mut Serve<Out>, clock: &stund::Manual) -> u32 {
    let mut left = Duration::from_secs(60);
    let mut wakes = 0;
    while !left.is_zero() && wakes < 2000 {
        let w = s.next_wait().min(left);
        clock.advance(w);
        left -= w;
        s.last_frame = stund::Instant::now();
        assert!(s.tick(b) == Next::Go);
        wakes += 1;
    }
    wakes
}

/// [D] An idle runner (the link up, no attempt) wakes only for the hub's ping: no 100 ms beat, no `ready` every 2 s.
#[test]
fn an_idle_runner_wakes_only_for_the_ping() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let allowed: u32 = ALLOWED.iter().map(|(_, n)| n).sum();
        let wakes = wakes_in_a_minute(b, &mut s, &clock);
        assert!(
            wakes <= allowed + 1,
            "{wakes} wakes in an idle minute; allowed {ALLOWED:?}"
        );
    })
    .unwrap();
}

/// [D] (the stale check) Each DEBT row has its owner plan and still beats: in its runner the loop waits no longer than
/// `READY_EVERY`, where the idle runner waits for its ping. A row whose fix landed fails here, and goes.
#[test]
fn a_debt_row_still_beats() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let base = idle(b, d.path()).next_wait();
        assert!(
            base > super::super::READY_EVERY,
            "an idle runner waits: {base:?}"
        );
        for (site, owner, beating) in DEBT {
            assert!(
                owner == BATCH_8B || owner == WATCH_OWNER,
                "{site}: no owner plan"
            );
            let dir = tempfile::tempdir().unwrap();
            let s = beating(b, dir.path());
            let w = s.next_wait();
            assert!(
                w <= super::super::READY_EVERY,
                "{site} no longer beats ({w:?}): its row is paid and must go"
            );
        }
    })
    .unwrap();
}

/// [D] (runners repair batch 11, the `copies_tick` DEBT row) An export that waits for its credit has no timer: the loop
/// wakes for it when the link's writer takes a chunk or a read ends (an event), never on a beat, so its wait is the idle
/// runner's wait (the ping), and it is the same with the export's file gone from the map.
#[test]
fn an_export_waiting_for_its_credit_has_no_timer() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let base = idle(b, d.path()).next_wait();
        let dir = tempfile::tempdir().unwrap();
        let mut s = idle(b, dir.path());
        s.disk
            .copies
            .export_for_test(crate::artifact::export::Staged {
                path: dir.path().join("staged"),
                id: "x".into(),
                total: 1 << 20,
            });
        assert!(
            s.next_wait() > super::super::READY_EVERY && s.next_wait() <= base,
            "an export sets a beat: {:?} (idle {base:?})",
            s.next_wait()
        );
    })
    .unwrap();
}

/// [D] A `ready` that is due (an admission or a refusal for room asked for it) is read at once: the wait is zero.
#[test]
fn a_ready_that_is_due_makes_the_wait_zero() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        s.ready_due = true;
        assert_eq!(s.next_wait(), Duration::ZERO);
    })
    .unwrap();
}

/// [D] A held attempt's grace is a deadline: the loop sleeps to it, not to the next 100 ms beat.
#[test]
fn a_held_attempts_grace_is_the_loops_next_deadline() {
    // (the fake's loop has no folder watch and keeps its beat, so the grace is read as its own deadline)
    assert_eq!(grace_wait(1003, 1000), Duration::from_secs(3));
    assert_eq!(
        grace_wait(1000, 1000),
        super::super::TICK,
        "over, not reaped"
    );
    assert_eq!(grace_wait(990, 1000), super::super::TICK);
    // a held attempt in the loop's own memory is read by `next_wait` through it
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, _, _) = running_j1(b, d.path());
        s.ready_due = false;
        let l = s.live.get_mut(&("j1".to_string(), 1)).unwrap();
        l.meta.record.phase = Phase::Held {
            launched: 1,
            until: super::super::now_s() + 3,
        };
        assert!(s.next_wait() <= Duration::from_secs(3));
    })
    .unwrap();
}

use super::super::wait::{END_TRIES, NoTrigger, ReadyWake, grace_wait, unit_look};
use forseti::attempt::Release;

/// [D] With a pressure trigger on the platform `ready` has no timer: the read follows the trigger's event.
#[test]
fn with_a_pressure_trigger_the_ready_has_no_timer() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, calls, _) = serve(b, d.path());
        saman::lock(&calls).psi_trigger = true;
        hello(b, &mut s);
        assert_eq!(s.ready_wake(), ReadyWake::Event);
        assert!(!s.fallback_said(), "no fallback, nothing said");
    })
    .unwrap();
}

/// [D] Without one the timer stays, for a typed reason, and the log says so once, not at each look.
#[test]
fn without_a_pressure_trigger_the_ready_timer_is_said_once() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, _, _) = serve(b, d.path());
        hello(b, &mut s);
        assert_eq!(s.ready_wake(), ReadyWake::Timer(NoTrigger::Platform));
        assert!(s.fallback_said(), "the fallback was said in the log");
    })
    .unwrap();
}

/// [D] The trigger's event makes the next `ready` due.
#[test]
fn a_pressure_event_makes_the_ready_due() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, calls, _) = serve(b, d.path());
        saman::lock(&calls).psi_trigger = true;
        hello(b, &mut s);
        assert!(!s.ready_due);
        s.pressure_event();
        assert!(s.ready_due);
        assert_eq!(s.next_wait(), Duration::ZERO);
    })
    .unwrap();
}

/// [D] (the pump flake: a timer flag asked after a unit that a watch already covers) The unit look follows its own
/// `cgroup.events` word, or the folder's word where no unit is watched; the 2 s timer counts only with no watch at all.
#[test]
fn a_watched_unit_is_looked_at_on_its_own_word_not_on_the_timer() {
    // watched loop, watched unit: only its own word
    assert!(
        !unit_look(true, true, false, true),
        "the timer must not count"
    );
    assert!(unit_look(true, true, true, false));
    // watched loop, no unit watch: the folder's word is the only one
    assert!(unit_look(true, false, false, false));
    // no watch at all: the timer
    assert!(unit_look(false, false, false, true));
    assert!(!unit_look(false, false, false, false));
}

/// [D] The pump asks `unit_look` (not the timer) whether to look at an attempt's unit. In a loop with a folder watch, a
/// unit that no watch covers is looked at at each pass, whatever the timer says; a watched unit only when its own word
/// came, whatever the timer says. A pump that took the timer's flag as it is would fail both halves.
#[test]
fn the_pump_looks_at_a_unit_as_unit_look_says() {
    use super::super::watch::Watch;
    saman::entry(|b| {
        // a platform with no file watch says so, typed: there is no watched loop to look at
        let probe = tempfile::tempdir().unwrap();
        let (tx0, _rx0) = std::sync::mpsc::channel();
        let (folder, unit) = (
            super::super::Event::Changed,
            super::super::Event::UnitChanged,
        );
        if let Err(e) = Watch::new(probe.path(), tx0, folder, unit) {
            assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
            return;
        }
        let result = |d: &Path| attempts::dir(&d.join("root"), "j1", 1).join(RESULT);
        // a watched loop, the unit covered by no watch: looked at though the timer says no
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, _, up) = running_j1(b, d.path());
        let (tx, _rx) = std::sync::mpsc::channel();
        s.watch = Some(Watch::new(&d.path().join("root"), tx, folder, unit).unwrap());
        saman::lock(&up).clear();
        assert!(s.pump(b, false) == Next::Go);
        assert!(
            eitri::fs::present(b, result(d.path())),
            "the unit that ended was looked at: the folder's word is the only one"
        );

        // a watched loop, the unit covered by its own watch: not looked at on the timer, looked at on its word
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, _, up) = running_j1(b, d.path());
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut w = Watch::new(&d.path().join("root"), tx, folder, unit).unwrap();
        let events = d.path().join("cgroup.events");
        eitri::replace_file(b, &events, b"populated 1\n").unwrap();
        w.add_unit(key(), &events).unwrap();
        s.watch = Some(w);
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        assert!(
            !eitri::fs::present(b, result(d.path())),
            "the timer's word does not count where the unit's own watch speaks"
        );
        s.unit_dirty.insert(key());
        assert!(s.pump(b, false) == Next::Go);
        assert!(
            eitri::fs::present(b, result(d.path())),
            "the unit's own word makes the look"
        );
    })
    .unwrap();
}

/// [D] An end that fails again and again is bounded: it is retried `END_TRIES - 1` times, and the last failure gives
/// the attempt up (`Closed{Swept}`, gone from the live ones, no retry left).
#[test]
fn an_end_that_keeps_failing_is_given_up_after_its_tries() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut s = running_j1(b, d.path()).0;
        let k = ("j1".to_string(), 1);
        let e = villa::Error::internal("the end fails".to_string());
        for n in 1..END_TRIES {
            s.end_failed(&k, &e);
            assert!(s.retest.contains_key(&k), "try {n} is retried");
            s.retest.remove(&k);
        }
        s.end_failed(&k, &e);
        assert!(
            !s.retest.contains_key(&k),
            "the last failure is not retried"
        );
        assert!(!s.live.contains_key(&k), "the attempt is given up");
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        let phase = attempts::read_meta(b, &dir).unwrap().record.phase;
        assert_eq!(
            phase,
            Phase::Closed {
                why: Release::Swept
            }
        );
    })
    .unwrap();
}

/// [D] The tries an end gets are the runner's `[retry] end_tries` (5 without): `runner.conf` names it, and with 2 the
/// second failure gives the attempt up, where the default would try again.
#[test]
fn a_changed_end_tries_changes_how_often_an_end_is_tried() {
    use super::super::platform::end_tries;
    assert_eq!(end_tries(""), END_TRIES);
    assert_eq!(end_tries("[retry]\nend_tries = 2\n"), 2);
    assert_eq!(
        end_tries("[retry]\nend_tries = 0\n"),
        END_TRIES,
        "0 is none"
    );
    assert_eq!(end_tries("[slots]\nend_tries = 2\n"), END_TRIES);
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, calls, _up) = running_j1(b, d.path());
        saman::lock(&calls).end_tries = Some(2);
        let k = ("j1".to_string(), 1);
        let e = villa::Error::internal("the end fails".to_string());
        s.end_failed(&k, &e);
        assert!(s.live.contains_key(&k), "the first failure is tried again");
        s.retest.remove(&k);
        s.end_failed(&k, &e);
        assert!(!s.live.contains_key(&k), "the second one gives it up");
    })
    .unwrap();
}

/// [D] (C8 of the concurrency audit) An end that a full class refused (`Unavailable`: no thread of its class was free for
/// it) is not a failure of the end: it waits for the class and is never given up, however many ends crowd the class. Only
/// a call that ran and failed, or died, counts toward the tries.
#[test]
fn an_end_a_full_class_refused_is_retried_and_never_given_up() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut s = running_j1(b, d.path()).0;
        let k = ("j1".to_string(), 1);
        let full =
            villa::Error::unavailable("the `serve-attempt` blocking class is full".to_string());
        for _ in 0..(3 * END_TRIES) {
            s.end_failed(&k, &full);
            assert!(s.retest.contains_key(&k), "retried");
            s.retest.remove(&k);
        }
        assert!(s.live.contains_key(&k), "the attempt is still ours");
        assert!(!s.end_tries.contains_key(&k), "none counted");
    })
    .unwrap();
}

/// [D] (C8 of the concurrency audit, the pool folders) The lent pool folders go with the end's call, taken inside it. A call
/// that never ran (its class was full, or it died before its work) has not taken them: they are back with the attempt, so
/// its next end releases them. A call that ran took them, and a failure after that gives nothing back.
#[test]
fn a_refused_end_gives_the_lent_pool_folders_back_to_its_attempt() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut s = running_j1(b, d.path()).0;
        let k = ("j1".to_string(), 1);
        let lent = || {
            std::sync::Mutex::new(Some(crate::serve::results::Starts {
                starts: vec![],
                tree: vec![("w".into(), "1".into())],
            }))
        };
        assert!(s.live[&k].pool.is_none(), "the attempt lent none yet");
        // the call was refused: its work never ran, so the folders are still in its hand
        let full = villa::Error::unavailable("the `serve-end` blocking class is full".to_string());
        s.end_refused(&lent(), &k, &full);
        let back = s
            .live
            .get_mut(&k)
            .and_then(|l| l.pool.take())
            .expect("the lent folders came back");
        assert_eq!(back.tree.len(), 1);
        // the work ran and took them: nothing comes back
        let taken = lent();
        saman::lock(&taken).take();
        s.end_refused(
            &taken,
            &k,
            &villa::Error::internal("the end failed".to_string()),
        );
        assert!(
            s.live[&k].pool.is_none(),
            "folders the call took are its own"
        );
    })
    .unwrap();
}

/// [D] (C8 of the concurrency audit) The end of an attempt that builds no artifact runs on the class of the ends
/// ([`calls::END`]), not on the one of the starts, so ends that walk big trees never hold a start, and a burst of starts
/// never refuses an end; the commit of an artifact has its class too.
#[test]
fn an_end_has_a_class_of_its_own() {
    assert!(std::ptr::eq(
        super::super::pump::end_class(false),
        &super::super::calls::END
    ));
    assert!(std::ptr::eq(
        super::super::pump::end_class(true),
        &super::super::calls::COMMIT
    ));
}

/// [D] A good end clears the failure count of its attempt: the tries of an end that failed and then went well are not
/// held against the next end (here, the attempt is made live again by a new run of the same key).
#[test]
fn a_good_end_clears_the_failure_count() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut s = running_j1(b, d.path()).0;
        let k = key();
        let e = villa::Error::internal("the end fails".to_string());
        for _ in 1..END_TRIES {
            s.end_failed(&k, &e);
        }
        assert_eq!(s.end_tries.get(&k), Some(&(END_TRIES - 1)));
        s.end_done_for_test(b, &k);
        assert!(!s.end_tries.contains_key(&k), "a good end clears the count");
    })
    .unwrap();
}

/// [D] (the allocator design, 5.3.4; audit fault 4) While the controller acts it arms one bounded re-read: the calm that
/// lets it thaw a job is no event (a pressure trigger fires when pressure rises, never when it falls). An idle runner waits
/// for its ping; with a re-read armed it wakes at it, and waits for its ping again once the re-read is disarmed. No beat.
#[test]
fn an_armed_re_read_is_the_one_wake_of_an_acting_controller() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let mut s = idle(b, d.path());
        assert!(s.next_wait() > super::super::READY_EVERY, "idle: no beat");
        // the controller's `Ctl` is the deadline's one store (L7 of the 2026-12-21 old-code audit)
        s.link.ctl = Some(forseti::control::Ctl {
            state: forseti::control::State::Fill,
            settle_until_ms: None,
            under_windows: 0,
            reread_at_ms: Some(super::super::control_link::ctl_ms() + 1000),
            slowed: vec![],
            unended: vec![],
            refused: vec![],
            tokens: 1,
            sent: None,
            empty_since_ms: None,
            with_jobs_mib: None,
            above: None,
            disk_windows: 0,
            disk_work: Default::default(),
            disk_window: None,
            pause: None,
        });
        assert!(
            s.next_wait() <= Duration::from_secs(1),
            "the re-read wakes: {:?}",
            s.next_wait()
        );
        if let Some(c) = s.link.ctl.as_mut() {
            c.reread_at_ms = None;
        }
        assert!(
            s.next_wait() > super::super::READY_EVERY,
            "no re-read, no wake"
        );
    })
    .unwrap();
}
