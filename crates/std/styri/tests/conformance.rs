//! The control-loops standard's conformance test: a toy loop through `Loop`, `Decision` and `Band`
//! (docs/develop/standards/control-loops.md).
//!
//! test-pattern: plain cases over a pure step; no clock and no threads.

use styri::{Band, Decision, Levels, Loop, Reason};

/// A fan that runs while a temperature is high: on over 70, off under 60.
struct Fan;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Why {
    Hot { c: f64 },
    Cool { c: f64 },
}

impl Reason for Why {
    fn code(&self) -> &'static str {
        match self {
            Why::Hot { .. } => "hot",
            Why::Cool { .. } => "cool",
        }
    }

    fn words(&self) -> String {
        match self {
            Why::Hot { c } => format!("{c:.1} C is over the band"),
            Why::Cool { c } => format!("{c:.1} C is under the band"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    On,
    Off,
}

impl Loop for Fan {
    type State = bool;
    type Facts = f64;
    type Event = ();
    type Action = Act;
    type Reason = Why;
    type Targets = Band;
    type Settings = ();

    fn step(on: &bool, c: &f64, _: &(), band: &Band, _: &()) -> (bool, Vec<Decision<Act, Why>>) {
        let now = band.holds(*on, *c);
        let out = match (*on, now) {
            (false, true) => vec![Decision::new(Act::On, Why::Hot { c: *c })],
            (true, false) => vec![Decision::new(Act::Off, Why::Cool { c: *c })],
            _ => vec![],
        };
        (now, out)
    }
}

// [A] A high-side band moves in past `enter` and out past `leave`, and holds between the two: no flap at one level.
#[test]
fn a_band_moves_at_two_levels_and_holds_between() {
    let band = Band::new(70.0, 60.0).unwrap();
    let mut on = false;
    let mut acts = vec![];
    for c in [65.0, 71.0, 65.0, 69.0, 59.0, 65.0] {
        let (next, ds) = Fan::step(&on, &c, &(), &band, &());
        on = next;
        acts.extend(ds.into_iter().map(|d| {
            let (a, r) = d.into_parts();
            (a, r.code())
        }));
    }
    assert_eq!(acts, [(Act::On, "hot"), (Act::Off, "cool")]);
    let low = Band::new(10.0, 20.0).unwrap();
    assert!(
        low.holds(false, 5.0),
        "a low-side band moves in under enter"
    );
    assert!(!low.holds(false, 15.0), "and not between the levels");
    assert!(low.holds(true, 15.0), "it stays in between the levels");
    assert!(!low.holds(true, 20.0), "and moves out at leave");
}

// [A] A band of one level is refused, also from a setting.
#[test]
fn a_band_of_one_level_is_refused() {
    assert!(Band::new(30.0, 30.0).is_err());
    assert!(Band::new(f64::NAN, 1.0).is_err());
    let one: Result<Band, _> = serde_json::from_str(r#"{"enter":5.0,"leave":5.0}"#);
    assert!(one.is_err(), "{one:?}");
    let two: Band = serde_json::from_str(r#"{"enter":5.0,"leave":9.0}"#).unwrap();
    assert_eq!(
        Levels::from(two),
        Levels {
            enter: 5.0,
            leave: 9.0
        }
    );
}

// [A] A decision carries its reason, in words for the user.
#[test]
fn a_decision_carries_its_reason() {
    let d = Decision::new(Act::On, Why::Hot { c: 71.0 });
    assert_eq!(d.action(), &Act::On);
    assert_eq!(d.reason().words(), "71.0 C is over the band");
}
