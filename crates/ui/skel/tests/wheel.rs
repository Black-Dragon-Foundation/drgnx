//! The wheel's accumulator (`skel::wheel`): small records add up to whole notches, and the fraction is lost only when
//! the window, the source or the direction changes. test-pattern: a sequence of records, the steps after each.

use skel::event::ScrollEv;
use skel::wheel::{Steps, Wheel};

fn wheel(v120y: i32) -> ScrollEv {
    ScrollEv {
        v120y,
        ..ScrollEv::default()
    }
}

#[test]
fn notches_carry_the_remainder() {
    let mut w = Wheel::new();
    assert_eq!(w.feed(1, &wheel(50)), None, "a fraction of a notch");
    assert_eq!(
        w.feed(1, &wheel(50)),
        None,
        "100 of 120 is still no whole notch"
    );
    assert_eq!(
        w.feed(1, &wheel(40)),
        Some(Steps::Notches { dx: 0, dy: 1 }),
        "140 is one notch and 20 left"
    );
    assert_eq!(
        w.feed(1, &wheel(100)),
        Some(Steps::Notches { dx: 0, dy: 1 }),
        "the 20 left count: 120"
    );
    assert_eq!(
        w.feed(1, &wheel(240)),
        Some(Steps::Notches { dx: 0, dy: 2 })
    );
}

#[test]
fn a_direction_change_resets() {
    let mut w = Wheel::new();
    assert_eq!(w.feed(1, &wheel(100)), None);
    // up: the 100 down is dropped, so 100 up is no whole notch
    assert_eq!(w.feed(1, &wheel(-100)), None);
    assert_eq!(
        w.feed(1, &wheel(-20)),
        Some(Steps::Notches { dx: 0, dy: -1 })
    );
}

#[test]
fn a_new_window_or_source_resets() {
    let mut w = Wheel::new();
    assert_eq!(w.feed(1, &wheel(100)), None);
    assert_eq!(w.feed(2, &wheel(100)), None, "another window starts afresh");
    let finger = ScrollEv {
        source: 1,
        ..wheel(100)
    };
    assert_eq!(w.feed(2, &finger), None, "another source starts afresh");
    assert_eq!(
        w.feed(2, &wheel(20)),
        None,
        "back to the first source: 20, not 120"
    );
}

#[test]
fn a_continuous_record_carries_its_pixels_and_a_stop_empties_the_accumulator() {
    let mut w = Wheel::new();
    assert_eq!(w.feed(1, &wheel(100)), None);
    let pixels = ScrollEv {
        dy: 3.5,
        ..ScrollEv::default()
    };
    assert_eq!(w.feed(1, &pixels), Some(Steps::Pixels { dx: 0.0, dy: 3.5 }));
    let stop = ScrollEv {
        stop: 1,
        ..ScrollEv::default()
    };
    assert_eq!(w.feed(1, &stop), Some(Steps::Stop));
    assert_eq!(
        w.feed(1, &wheel(100)),
        None,
        "the 100 before the stop is gone"
    );
}
