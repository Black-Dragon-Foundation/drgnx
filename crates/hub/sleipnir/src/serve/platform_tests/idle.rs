//! The runner's idle minute (runners repair, batch 8; the rule: events, not timers). An idle runner wakes only at the
//! deadlines the ALLOWED table names; a deadline that an event can replace is DEBT, with its owner and a check that the
//! debt is still owed.
//!
//! test-pattern: [D] `serve` driven by hand on `stund::Manual`; the loop's wait is `next_wait`.

use super::*;
use forseti::attempt::Phase;

/// What may wake an idle runner in a minute (a protocol's own period: no event can replace it).
const ALLOWED: [(&str, u32); 1] = [("ping", 6)];

/// What wakes an idle runner today for want of an event source, and who removes it (batch 8's later tasks).
/// Each row is checked: when its count falls to zero the row must go.
const DEBT: [(&str, &str); 0] = [];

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
            "{wakes} wakes in an idle minute; allowed {ALLOWED:?}, debt {DEBT:?}"
        );
        assert!(
            DEBT.iter()
                .all(|(site, owner)| !site.is_empty() && !owner.is_empty()),
            "a debt row names its site and its owner"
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
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let mut s = running_j1(b, d.path()).0;
        let l = s.live.get_mut(&("j1".to_string(), 1)).unwrap();
        let launched = 1;
        l.meta.record.phase = Phase::Held {
            launched,
            until: super::super::now_s() + 3,
        };
        let w = s.next_wait();
        assert!(
            w > Duration::from_secs(1) && w <= Duration::from_secs(3),
            "the wait is the time to the grace's end: {w:?}"
        );
    })
    .unwrap();
}
