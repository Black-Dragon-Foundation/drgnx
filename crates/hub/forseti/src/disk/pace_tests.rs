//! The disk pass's pace (R3): rule tests on built facts, no clock and no I/O, and a property over random traces.

use proptest::prelude::*;

use super::pace::*;

const S: Settings = Settings {
    io_pct: 20.0,
    max_ms: 60_000,
    window_ms: 2_000,
};

fn facts(io: Option<f64>, now_ms: u64) -> Facts {
    Facts { io_pct: io, now_ms }
}

// [D] pure: under the target the slice goes, and the state has no wait
#[test]
fn a_calm_disk_lets_the_slice_go() {
    let (st, d) = step(
        &State::default(),
        &facts(Some(5.0), 1_000),
        &Event::Slice,
        &S,
    );
    assert_eq!(d.action(), &Action::Go);
    assert_eq!(
        d.reason(),
        &Reason::Calm {
            io_pct: 5.0,
            target: 20.0
        }
    );
    assert_eq!(st.waiting_since_ms, None);
}

// [D] pure: at or over the target the slice waits, and the re-read is one window later
#[test]
fn a_pressed_disk_waits_one_window_and_remembers_when_it_began() {
    let (st, d) = step(
        &State::default(),
        &facts(Some(20.0), 1_000),
        &Event::Slice,
        &S,
    );
    assert_eq!(
        d.action(),
        &Action::Wait {
            reread_at_ms: 3_000
        }
    );
    assert_eq!(
        d.reason(),
        &Reason::Pressed {
            io_pct: 20.0,
            target: 20.0
        }
    );
    assert_eq!(st.waiting_since_ms, Some(1_000));
    // a later window, still pressed: the wait keeps its start
    let (st, d) = step(&st, &facts(Some(40.0), 3_000), &Event::Look, &S);
    assert_eq!(
        d.action(),
        &Action::Wait {
            reread_at_ms: 5_000
        }
    );
    assert_eq!(st.waiting_since_ms, Some(1_000));
    // calm again: the slice goes and the wait ends
    let (st, d) = step(&st, &facts(Some(3.0), 5_000), &Event::Look, &S);
    assert_eq!(d.action(), &Action::Go);
    assert_eq!(st.waiting_since_ms, None);
}

// [D] pure: the re-read is never after the wait's limit
#[test]
fn the_last_re_read_is_at_the_limit() {
    let st = State {
        waiting_since_ms: Some(0),
    };
    let (_, d) = step(&st, &facts(Some(50.0), 59_000), &Event::Look, &S);
    assert_eq!(
        d.action(),
        &Action::Wait {
            reread_at_ms: 60_000
        }
    );
}

// [D] pure: after `pace-max` the slice goes, busy or not
#[test]
fn a_wait_of_pace_max_lets_the_slice_go() {
    let st = State {
        waiting_since_ms: Some(1_000),
    };
    let (st, d) = step(&st, &facts(Some(90.0), 61_000), &Event::Look, &S);
    assert_eq!(d.action(), &Action::Go);
    assert_eq!(
        d.reason(),
        &Reason::WaitedOut {
            waited_ms: 60_000,
            max_ms: 60_000
        }
    );
    assert_eq!(st.waiting_since_ms, None);
}

// [D] pure: no pressure source: the slice goes at once (the written rule for a machine with no PSI)
#[test]
fn no_pressure_source_never_waits() {
    let (st, d) = step(&State::default(), &facts(None, 1_000), &Event::Slice, &S);
    assert_eq!(d.action(), &Action::Go);
    assert_eq!(d.reason(), &Reason::NoPressure);
    assert_eq!(st.waiting_since_ms, None);
}

/// A simulated pass of SLICES slices on a disk whose IO full share at each ms is IO_AT: each slice asks the pace,
/// waits to its re-read while pressed, and takes 500 ms when it goes. The time the pass ends, ms.
fn simulated_pass(slices: u32, io_at: &dyn Fn(u64) -> f64) -> u64 {
    let mut now = 0u64;
    for _ in 0..slices {
        let mut st = State::default();
        let mut event = Event::Slice;
        loop {
            let (next, d) = step(&st, &facts(Some(io_at(now)), now), &event, &S);
            st = next;
            match *d.action() {
                Action::Go => break,
                Action::Wait { reread_at_ms } => {
                    now = reread_at_ms;
                    event = Event::Look;
                }
            }
        }
        now += 500;
    }
    now
}

// [S] simulation: a disk that is busy for 10 s holds a pass of 4 slices for those 10 s only; one that stays busy holds
// each slice for `pace-max` and no more, so the pass always ends
#[test]
fn a_simulated_pass_waits_out_a_burst_and_never_more_than_pace_max_a_slice() {
    let calm = simulated_pass(4, &|_| 5.0);
    assert_eq!(calm, 2_000, "a calm disk never waits");
    let burst = simulated_pass(4, &|t| if t < 10_000 { 80.0 } else { 5.0 });
    assert_eq!(
        burst,
        10_000 + 2_000,
        "the first slice waits out the burst, window by window"
    );
    let busy = simulated_pass(4, &|_| 80.0);
    assert_eq!(
        busy,
        4 * (S.max_ms + 500),
        "a disk that stays busy holds each slice for pace-max"
    );
}

proptest! {
    // [P] property: over any trace, every wait has a re-read time in the future, within the limit, and a wait never
    // outlives `pace-max`: the pass always gets to go
    #[test]
    fn every_wait_ends_by_pace_max(
        ios in proptest::collection::vec(proptest::option::of(0.0f64..100.0), 1..60),
        steps in proptest::collection::vec(1u64..5_000, 1..60),
    ) {
        let mut st = State::default();
        let mut now = 0u64;
        let mut event = Event::Slice;
        for (io, dt) in ios.iter().zip(steps.iter().cycle()) {
            let (next, d) = step(&st, &facts(*io, now), &event, &S);
            match *d.action() {
                Action::Go => {
                    prop_assert_eq!(next.waiting_since_ms, None);
                    event = Event::Slice;
                }
                Action::Wait { reread_at_ms } => {
                    let since = next.waiting_since_ms.expect("a wait has its start");
                    prop_assert!(reread_at_ms > now);
                    prop_assert!(reread_at_ms <= since + S.max_ms);
                    prop_assert!(now < since + S.max_ms);
                    event = Event::Look;
                }
            }
            st = next;
            now += dt;
        }
    }
}
