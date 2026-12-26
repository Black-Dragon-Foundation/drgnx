//! What the views share (`app/src/views.rs`). test-pattern: pure rules on typed values; the head's document is built on a
//! real engine and read as the text a screen reader reads.

use super::*;
use erindi::{CloseReason, DialFailure, State};
use std::sync::Arc;
use tafl::Engine;

#[test]
fn the_hub_away_text_follows_the_typed_state() {
    // the hub answers, or is dialled for the first time: nothing is away
    assert_eq!(away_text(&State::Connecting { attempt: 0 }), "");
    assert_eq!(away_text(&State::Handshake { attempt: 0 }), "");
    // a failure says its typed reason, in the one sentence
    let gave_up = State::GaveUp {
        why: DialFailure::NoSocket,
    };
    assert_eq!(away_text(&gave_up), "Hub not connected: no hub is running.");
    let refused = State::GaveUp {
        why: DialFailure::Refused,
    };
    assert_eq!(
        away_text(&refused),
        "Hub not connected: the hub refused the connection."
    );
    let closed = State::Closed {
        why: CloseReason::AppExit,
    };
    assert_eq!(away_text(&closed), "The link to the hub is closed.");
}

#[test]
fn the_filter_matches_names_without_regard_to_case() {
    assert!(matches("gate", "gateway.rs"));
    assert!(matches("GATE", "delegate.rs"));
    assert!(matches("", "anything"));
    assert!(!matches("gate", "frame.rs"));
    // the text must be in the name in one piece
    assert!(!matches("gtw", "gateway.rs"));
}

#[test]
fn the_count_reads_found_of_all() {
    assert_eq!(count_line(5, 9412), "5 of 9,412");
    assert_eq!(count_line(0, 0), "0 of 0");
    assert_eq!(count_line(1000, 1_234_567), "1,000 of 1,234,567");
}

#[test]
fn the_head_says_what_is_on_and_what_is_away() {
    let mut e = Engine::new(
        Arc::new(saman::Executor::new(1).unwrap()),
        Arc::new(crate::displays::Clock),
    );
    let mut docs = mynd::Documents::new();
    docs.present::<Head>();
    docs.register("head", |ui, a| {
        let h = a.obj::<Head>(0)?;
        ui.show(h);
        Ok(())
    });
    let head = Head {
        title: "drgnx".into(),
        listing: true,
        away: "Hub not connected: no hub is running.".into(),
        changed_on: true,
        filtering: true,
        filter: "gate".into(),
        found: 5,
        of: 9412,
    };
    let h = e.write(tafl::Origin::Model, |w| w.insert(head));
    let at = mynd::Placement {
        window: 1,
        rect: mynd::LpRect::default(),
    };
    let inst = docs
        .open(&mut e, "head", mynd::Args::new().with_obj(h), at)
        .unwrap();
    let root = docs.root(inst).unwrap();
    docs.sync(&mut e);
    assert_eq!(
        docs.text(&mut e, root),
        "drgnx Changed Hub away Listing\u{2026} New file Filter Collapse all Changed files only gate 5 of 9,412 Hub not connected: no hub is running."
    );
    // every chip and note leaves when its state does
    e.write(tafl::Origin::Model, |w| {
        h.update(w, |m| {
            m.listing = false;
            m.away = String::new();
            m.changed_on = false;
            m.filtering = false;
        });
    });
    docs.sync(&mut e);
    assert_eq!(
        docs.text(&mut e, root),
        "drgnx New file Filter Collapse all Changed files only"
    );
}

#[test]
fn the_icons_of_the_head_are_in_the_look_set() {
    for name in ICONS {
        assert!(
            glitnir::icon::shapes(name).is_some(),
            "the look's set has no icon `{name}`"
        );
    }
}
