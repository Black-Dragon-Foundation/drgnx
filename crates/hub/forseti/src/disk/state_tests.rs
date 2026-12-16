//! test-pattern: pure (D): a state and an event in, a state out; no clock, no files.

use super::plan::{Evict, Why};
use super::state::*;

fn evict(id: &str) -> Evict {
    Evict {
        id: id.into(),
        step: 5,
        why: Why::Total,
        score: Some(1.5),
        rule: "disk.total".into(),
    }
}

fn kept() -> ItemState {
    ItemState::Kept {
        why: KeptWhy::InBudget,
    }
}

fn step(s: &ItemState, e: Event) -> ItemState {
    transition(s, &e).unwrap_or_else(|err| panic!("{s:?} on {e:?}: {err}"))
}

/// [D] pure (spec §6.1): the diagram's exits lead where it says, and each state names its reason.
#[test]
fn the_diagram_leads_where_it_says() {
    let s = step(&ItemState::Making, Event::Made);
    assert_eq!(s, kept());
    let s = step(&s, Event::Hold("job 7".into()));
    assert_eq!(s, ItemState::Held { by: "job 7".into() });
    let s = step(&s, Event::Release);
    assert_eq!(s, kept());
    let s = step(&s, Event::Plan(evict("i")));
    assert_eq!(s, ItemState::Doomed { evict: evict("i") });
    let refused = step(&s, Event::Refuse("in use".into()));
    assert_eq!(
        refused,
        ItemState::Kept {
            why: KeptWhy::Refused("in use".into())
        }
    );
    let s = step(&s, Event::Renamed("trash/3".into()));
    assert_eq!(
        s,
        ItemState::Trashed {
            evict: evict("i"),
            trash: "trash/3".into()
        }
    );
    assert_eq!(
        step(&s, Event::Renamed("trash/3".into())),
        s,
        "the rename again after a crash changes nothing"
    );
    let s = step(&s, Event::Emptied(77));
    assert_eq!(
        s,
        ItemState::Gone {
            evict: evict("i"),
            at: 77
        }
    );
    // an image goes by podman: no trash
    let image = step(
        &ItemState::Doomed {
            evict: evict("img"),
        },
        Event::Emptied(5),
    );
    assert_eq!(
        image,
        ItemState::Gone {
            evict: evict("img"),
            at: 5
        }
    );
    // a making that fails is recorded for removal at once
    let failed = step(
        &ItemState::Making,
        Event::MakeFailed {
            evict: evict("m"),
            trash: "trash/9".into(),
        },
    );
    assert_eq!(
        failed,
        ItemState::Trashed {
            evict: evict("m"),
            trash: "trash/9".into()
        }
    );
    for st in [ItemState::Making, kept(), s.clone(), failed, refused] {
        assert!(!st.reason().is_empty(), "{st:?} has a reason");
    }
    assert!(s.at_rest() && kept().at_rest() && !ItemState::Making.at_rest());
}

/// [D] pure (spec §2 I5, §6.1): an exit that the diagram has not is refused and says which; an active item is never
/// planned, a `Gone` record never comes back, and a name or a reason is never empty.
#[test]
fn exits_not_in_the_diagram_are_refused() {
    let held = ItemState::Held { by: "job 1".into() };
    assert!(
        transition(&held, &Event::Plan(evict("i"))).is_err(),
        "no active item is doomed"
    );
    assert!(transition(&ItemState::Making, &Event::Plan(evict("i"))).is_err());
    assert!(
        transition(&held, &Event::Hold("job 2".into())).is_err(),
        "a second holder"
    );
    assert!(
        transition(&kept(), &Event::Hold(String::new())).is_err(),
        "a holder has a name"
    );
    let doomed = ItemState::Doomed { evict: evict("i") };
    assert!(
        transition(&doomed, &Event::Refuse(String::new())).is_err(),
        "a refusal has a reason"
    );
    assert!(transition(&kept(), &Event::Emptied(1)).is_err());
    assert!(transition(&kept(), &Event::Made).is_err());
    let gone = ItemState::Gone {
        evict: evict("i"),
        at: 1,
    };
    for e in [
        Event::Made,
        Event::Hold("x".into()),
        Event::Plan(evict("i")),
        Event::Release,
        Event::Emptied(2),
    ] {
        assert!(transition(&gone, &e).is_err(), "{e:?} on a record");
    }
    let err = transition(&held, &Event::Plan(evict("i"))).expect_err("refused");
    assert!(err.message().contains("held"), "{}", err.message());
}

/// [D] pure (spec §6.4): a folder renamed into trash before a crash finishes its removal at restart: the host
/// renames again what is still outside and empties the trash; after `Emptied` it is `Gone`.
#[test]
fn a_crash_after_the_rename_finishes_the_removal() {
    let trashed = ItemState::Trashed {
        evict: evict("i"),
        trash: "trash/4".into(),
    };
    assert_eq!(
        on_restart(&trashed),
        RestartStep::FinishRemoval("trash/4".into())
    );
    let after = step(&trashed, Event::Restart);
    assert_eq!(after, trashed, "a restart keeps the record of the intent");
    assert_eq!(
        step(&after, Event::Emptied(9)),
        ItemState::Gone {
            evict: evict("i"),
            at: 9
        }
    );
    // between the record and the rename: the same intent, the same step
    let doomed = ItemState::Doomed { evict: evict("i") };
    assert_eq!(on_restart(&doomed), RestartStep::Replan);
    assert_eq!(
        step(&doomed, Event::Restart),
        kept(),
        "no file was touched in Doomed"
    );
}

/// [D] pure (runner disk owners design, test 28; spec §6.4) An item that was being made at the restart goes to trash only
/// when its maker's claim says the maker is dead: the table asks the claim (a live maker is another serve's process, and
/// a dead serve is not a dead maker), and the table of the other states holds.
#[test]
fn on_restart_of_making_checks_the_maker() {
    assert_eq!(on_restart(&ItemState::Making), RestartStep::CheckMaker);
    assert_eq!(
        on_restart(&ItemState::Held { by: "job 2".into() }),
        RestartStep::CheckHolder
    );
    assert_eq!(on_restart(&kept()), RestartStep::Stay);
    assert_eq!(
        on_restart(&ItemState::Gone {
            evict: evict("i"),
            at: 1
        }),
        RestartStep::Stay
    );
    // the host then records it as failed: the removal comes from the register, not from the files
    let s = step(&ItemState::Making, Event::Restart);
    let s = step(
        &s,
        Event::MakeFailed {
            evict: evict("o3"),
            trash: "trash/1".into(),
        },
    );
    assert_eq!(
        s,
        ItemState::Trashed {
            evict: evict("o3"),
            trash: "trash/1".into()
        }
    );
}
