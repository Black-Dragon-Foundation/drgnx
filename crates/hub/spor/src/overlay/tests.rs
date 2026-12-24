//! The overlay's one state table: what each event does to each state.
//!
//! test-pattern: property (proptest over random event sequences, restarts included; the plain tests are one case each)

use super::*;
use proptest::prelude::*;

fn base(paths: &[(&str, &str)]) -> BTreeMap<String, String> {
    paths
        .iter()
        .map(|(p, h)| ((*p).to_owned(), (*h).to_owned()))
        .collect()
}

fn changed(path: &str, hash: &str) -> OverlayEvent {
    OverlayEvent::Changed {
        paths: vec![(path.to_owned(), hash.to_owned())],
    }
}

#[test]
fn a_change_after_check_makes_the_token_stale() {
    let s = step(&OverlayState::Empty, &changed("a.rs", "h1")).unwrap();
    assert_eq!(
        s,
        OverlayState::Open {
            changes: 1,
            base: base(&[("a.rs", "h1")])
        }
    );
    let s = step(
        &s,
        &OverlayEvent::Checked {
            token: "t1".into(),
            at: 5,
        },
    )
    .unwrap();
    assert_eq!(
        s,
        OverlayState::Checked {
            token: "t1".into(),
            at: 5,
            base: base(&[("a.rs", "h1")])
        }
    );
    // a change moves it back to open, with the disk hash of the first touch kept
    let s = step(&s, &changed("a.rs", "h-later")).unwrap();
    assert_eq!(
        s,
        OverlayState::Open {
            changes: 2,
            base: base(&[("a.rs", "h1")])
        }
    );
    // a second path is added to the base
    let s = step(&s, &changed("b.rs", "h2")).unwrap();
    assert_eq!(
        s,
        OverlayState::Open {
            changes: 3,
            base: base(&[("a.rs", "h1"), ("b.rs", "h2")])
        }
    );
}

#[test]
fn the_end_of_the_session_keeps_the_overlay_and_its_state() {
    let open = step(&OverlayState::Empty, &changed("a.rs", "h1")).unwrap();
    assert_eq!(step(&open, &OverlayEvent::SessionGone).unwrap(), open);
    let ended = step(&open, &OverlayEvent::Discarded).unwrap();
    assert!(step(&ended, &OverlayEvent::SessionGone).is_err());
}

#[test]
fn a_commit_needs_a_check_and_ends_the_overlay_for_good() {
    let open = step(&OverlayState::Empty, &changed("a.rs", "h1")).unwrap();
    let commit = OverlayEvent::Committed {
        commit: Some("abc".into()),
    };
    assert_eq!(
        step(&open, &commit),
        Err(Refused {
            state: "open",
            event: "committed"
        })
    );
    let checked = step(
        &open,
        &OverlayEvent::Checked {
            token: "t".into(),
            at: 1,
        },
    )
    .unwrap();
    // the commit begins only from the check's own token, and takes no change while it writes
    let start = |t: &str| OverlayEvent::CommitStarted { token: t.into() };
    assert!(step(&checked, &start("other")).is_err());
    assert!(step(&checked, &commit).is_err());
    let writing = step(&checked, &start("t")).unwrap();
    assert!(step(&writing, &changed("a.rs", "h")).is_err());
    assert!(step(&writing, &start("t")).is_err());
    assert_eq!(
        step(&writing, &OverlayEvent::CommitFailed).unwrap(),
        checked
    );
    // a restart in the middle: open again, so a new check reads the disk
    assert_eq!(
        step(&writing, &OverlayEvent::Restart).unwrap(),
        OverlayState::Open {
            changes: 1,
            base: base(&[("a.rs", "h1")])
        }
    );
    let ended = step(&writing, &commit).unwrap();
    assert_eq!(
        ended,
        OverlayState::Ended {
            why: EndWhy::Committed {
                commit: Some("abc".into())
            }
        }
    );
    // nothing changes an ended overlay
    for ev in [
        changed("a.rs", "h"),
        OverlayEvent::Discarded,
        OverlayEvent::SessionGone,
    ] {
        assert!(step(&ended, &ev).is_err(), "{ev:?}");
    }
    assert_eq!(step(&ended, &OverlayEvent::Restart).unwrap(), ended);
}

#[test]
fn a_disk_that_differs_diverges_the_overlay_and_a_rebase_opens_it_again() {
    let open = step(&OverlayState::Empty, &changed("a.rs", "h1")).unwrap();
    let diverged = step(
        &open,
        &OverlayEvent::DiskDiffers {
            files: vec!["a.rs".into()],
        },
    )
    .unwrap();
    assert_eq!(
        diverged,
        OverlayState::Diverged {
            files: vec!["a.rs".into()],
            base: base(&[("a.rs", "h1")])
        }
    );
    // a diverged overlay is not committed
    assert!(step(&diverged, &OverlayEvent::Committed { commit: None }).is_err());
    // the files must be named: a state with a reason
    assert!(step(&open, &OverlayEvent::DiskDiffers { files: Vec::new() }).is_err());
    let rebased = step(
        &diverged,
        &OverlayEvent::Rebased {
            base: base(&[("a.rs", "h9")]),
        },
    )
    .unwrap();
    assert_eq!(
        rebased,
        OverlayState::Open {
            changes: 1,
            base: base(&[("a.rs", "h9")])
        }
    );
    // a discard goes from every state
    assert_eq!(
        step(&diverged, &OverlayEvent::Discarded).unwrap(),
        OverlayState::Ended {
            why: EndWhy::Discarded
        }
    );
}

#[test]
fn the_overlay_hash_is_of_the_paths_and_their_texts_and_nothing_else() {
    let t = |pairs: &[(&str, Option<&str>)]| -> BTreeMap<String, Option<String>> {
        pairs
            .iter()
            .map(|(p, t)| ((*p).to_owned(), t.map(str::to_owned)))
            .collect()
    };
    let a = overlay_hash(&t(&[("a.rs", Some("x\n")), ("b.rs", None)]));
    assert_eq!(a.len(), 64);
    assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        a,
        overlay_hash(&t(&[("b.rs", None), ("a.rs", Some("x\n"))]))
    );
    // one byte of one text, one path, or a deleted file against an empty one: another hash
    assert_ne!(
        a,
        overlay_hash(&t(&[("a.rs", Some("y\n")), ("b.rs", None)]))
    );
    assert_ne!(
        a,
        overlay_hash(&t(&[("c.rs", Some("x\n")), ("b.rs", None)]))
    );
    assert_ne!(
        overlay_hash(&t(&[("b.rs", None)])),
        overlay_hash(&t(&[("b.rs", Some(""))]))
    );
    // the text that ends one path is not the start of the next
    assert_ne!(
        overlay_hash(&t(&[("a", Some("bc")), ("d", Some("e"))])),
        overlay_hash(&t(&[("a", Some("b")), ("cd", Some("e"))]))
    );
}

#[test]
fn a_state_reads_back_as_it_was_written() {
    let open = OverlayState::Open {
        changes: 2,
        base: base(&[("a.rs", "h1")]),
    };
    for s in [
        OverlayState::Empty,
        open,
        OverlayState::Checked {
            token: "t".into(),
            at: 2,
            base: base(&[("a.rs", "h1")]),
        },
        OverlayState::Diverged {
            files: vec!["a.rs".into()],
            base: base(&[("a.rs", "h1")]),
        },
        OverlayState::Committing {
            token: "t".into(),
            at: 2,
            base: base(&[("a.rs", "h1")]),
        },
        OverlayState::Ended {
            why: EndWhy::Committed { commit: None },
        },
        OverlayState::Ended {
            why: EndWhy::Discarded,
        },
    ] {
        assert_eq!(from_json(&to_json(&s).to_string()).unwrap(), s);
    }
    assert!(from_json("{\"s\":\"nope\"}").is_err());
}

fn event() -> impl Strategy<Value = OverlayEvent> {
    let path = prop::sample::select(vec!["a.rs", "b.rs"]);
    prop_oneof![
        4 => (path.clone(), prop::sample::select(vec!["h1", "h2"]))
            .prop_map(|(p, h)| changed(p, h)),
        3 => prop::sample::select(vec!["t1", "t2"])
            .prop_map(|t| OverlayEvent::Checked { token: t.into(), at: 1 }),
        1 => path.clone().prop_map(|p| OverlayEvent::DiskDiffers { files: vec![p.into()] }),
        1 => Just(OverlayEvent::Rebased { base: base(&[("a.rs", "h9")]) }),
        2 => Just(OverlayEvent::Committed { commit: None }),
        3 => prop::sample::select(vec!["t1", "t2"])
            .prop_map(|t| OverlayEvent::CommitStarted { token: t.into() }),
        1 => Just(OverlayEvent::CommitFailed),
        1 => Just(OverlayEvent::Discarded),
        2 => Just(OverlayEvent::SessionGone),
        2 => Just(OverlayEvent::Restart),
    ]
}

proptest! {
    /// Over any events, restarts included: a refused event changes nothing; a restart changes nothing and is its own repeat; a
    /// diverged overlay names its files; the end of the session changes no state; the end is final; and a discard ends every
    /// state that is not over.
    #[test]
    fn overlay_property_reasons_ends_stop_and_restart(events in prop::collection::vec(event(), 0..24)) {
        let mut s = OverlayState::Empty;
        for ev in events {
            let was = s.clone();
            match step(&s, &ev) {
                Ok(next) => s = next,
                Err(_) => prop_assert_eq!(&s, &was),
            }
            if ev == OverlayEvent::Restart {
                if matches!(was, OverlayState::Committing { .. }) {
                    prop_assert_eq!(s.word(), "open");
                } else {
                    prop_assert_eq!(&s, &was);
                }
                prop_assert_eq!(step(&s, &OverlayEvent::Restart).unwrap(), s.clone());
            }
            if let OverlayState::Diverged { files, .. } = &s {
                prop_assert!(!files.is_empty());
            }
            if ev == OverlayEvent::SessionGone {
                prop_assert_eq!(&s, &was);
            }
            if matches!(was, OverlayState::Ended { .. }) {
                prop_assert_eq!(&s, &was);
            }
        }
        // stop works from every state
        if !matches!(s, OverlayState::Ended { .. }) {
            prop_assert_eq!(
                step(&s, &OverlayEvent::Discarded).unwrap(),
                OverlayState::Ended { why: EndWhy::Discarded }
            );
        }
    }
}
