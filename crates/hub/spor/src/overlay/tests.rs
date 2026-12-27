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

fn checked(token: &str, paths: &[&str]) -> OverlayEvent {
    OverlayEvent::Checked {
        token: token.into(),
        at: 5,
        paths: paths.iter().map(|p| (*p).to_owned()).collect(),
    }
}

fn tokens(of: &[(&str, &[&str])]) -> Tokens {
    of.iter()
        .map(|(t, paths)| {
            let paths = paths.iter().map(|p| (*p).to_owned()).collect();
            ((*t).to_owned(), Checked { at: 5, paths })
        })
        .collect()
}

fn start(token: &str) -> OverlayEvent {
    OverlayEvent::CommitStarted {
        token: token.into(),
    }
}

fn released(paths: &[&str]) -> OverlayEvent {
    OverlayEvent::Released {
        paths: paths.iter().map(|p| (*p).to_owned()).collect(),
    }
}

/// A commit that wrote the files of WRITTEN, whose overlay texts have the hashes of NOW.
fn wrote_over(written: &[(&str, &str)], now: &[(&str, &str)]) -> OverlayEvent {
    OverlayEvent::Committed {
        commit: None,
        written: base(written),
        now: base(now),
    }
}

/// A commit that wrote PATHS, whose overlay texts are the written ones.
fn wrote(paths: &[&str]) -> OverlayEvent {
    let all: Vec<(&str, &str)> = paths.iter().map(|p| (*p, "w")).collect();
    wrote_over(&all, &all)
}

fn differs(path: &str) -> OverlayEvent {
    OverlayEvent::DiskDiffers {
        files: vec![path.into()],
    }
}

fn run(events: &[OverlayEvent]) -> OverlayState {
    events
        .iter()
        .fold(OverlayState::Empty, |s, ev| step(&s, ev).unwrap())
}

#[test]
fn a_change_after_check_makes_the_token_stale() {
    let s = run(&[changed("a.rs", "h1")]);
    assert_eq!(
        s,
        OverlayState::Open {
            changes: 1,
            base: base(&[("a.rs", "h1")]),
            tokens: Tokens::new(),
        }
    );
    let s = step(&s, &checked("t1", &["a.rs"])).unwrap();
    assert_eq!(
        s,
        OverlayState::Checked {
            base: base(&[("a.rs", "h1")]),
            tokens: tokens(&[("t1", &["a.rs"])]),
        }
    );
    // a change moves it back to open and drops the token, with the disk hash of the first touch kept
    let s = step(&s, &changed("a.rs", "h-later")).unwrap();
    assert_eq!(
        s,
        OverlayState::Open {
            changes: 2,
            base: base(&[("a.rs", "h1")]),
            tokens: Tokens::new(),
        }
    );
    assert!(step(&s, &start("t1")).is_err());
}

/// A token names its files: a change of another file does not drop it, and its commit releases only its files.
#[test]
fn a_change_of_another_file_keeps_the_token() {
    let s = run(&[
        changed("a.rs", "h1"),
        checked("ta", &["a.rs"]),
        changed("b.rs", "h2"),
    ]);
    assert_eq!(
        s,
        OverlayState::Open {
            changes: 2,
            base: base(&[("a.rs", "h1"), ("b.rs", "h2")]),
            tokens: tokens(&[("ta", &["a.rs"])]),
        }
    );
    let writing = step(&s, &start("ta")).unwrap();
    assert_eq!(
        step(&writing, &wrote(&["a.rs"])).unwrap(),
        OverlayState::Open {
            changes: 2,
            base: base(&[("b.rs", "h2")]),
            tokens: Tokens::new(),
        }
    );
    // the same file changed: the token is gone
    let s = step(&s, &changed("a.rs", "h1")).unwrap();
    assert!(step(&s, &start("ta")).is_err());
}

/// A commit of a part that fails leaves the word that is true: the whole overlay was not checked.
#[test]
fn a_failed_commit_of_a_part_goes_back_to_open() {
    let open = run(&[
        changed("a.rs", "h1"),
        changed("b.rs", "h2"),
        checked("ta", &["a.rs"]),
    ]);
    assert_eq!(open.word(), "open");
    let writing = step(&open, &start("ta")).unwrap();
    assert_eq!(step(&writing, &OverlayEvent::CommitFailed).unwrap(), open);
    // a restart in the middle: the files of the cut commit can be written in part, so their tokens are gone
    let after = step(&writing, &OverlayEvent::Restart).unwrap();
    assert_eq!(after.word(), "open");
    assert!(step(&after, &start("ta")).is_err());
}

/// A file whose overlay text is another one than the commit wrote stays, in every state, with the written text as its
/// base and no token of it.
#[test]
fn a_file_with_another_text_than_the_written_one_stays() {
    let open = run(&[
        changed("a.rs", "h1"),
        changed("b.rs", "h2"),
        checked("t", &["a.rs", "b.rs"]),
    ]);
    let writing = step(&open, &start("t")).unwrap();
    let cut = step(&writing, &OverlayEvent::Restart).unwrap();
    let late = wrote_over(
        &[("a.rs", "w"), ("b.rs", "w")],
        &[("a.rs", "x"), ("b.rs", "w")],
    );
    // the number of changes is the one from before the commit, as after a discard of a part
    let stays = OverlayState::Open {
        changes: 2,
        base: base(&[("a.rs", "w")]),
        tokens: Tokens::new(),
    };
    for from in [writing, cut] {
        assert_eq!(step(&from, &late).unwrap(), stays, "{from:?}");
    }
}

/// The disk changed under one file: the files of another token are still committed, and the state stays diverged.
#[test]
fn a_diverged_file_does_not_stop_the_commit_of_other_files() {
    let s = run(&[
        changed("a.rs", "h1"),
        changed("b.rs", "h2"),
        checked("ta", &["a.rs"]),
        checked("tb", &["b.rs"]),
        differs("a.rs"),
    ]);
    assert_eq!(s.word(), "diverged");
    assert!(step(&s, &start("ta")).is_err());
    let writing = step(&s, &start("tb")).unwrap();
    assert!(step(&writing, &changed("a.rs", "h")).is_err());
    assert_eq!(
        step(&writing, &wrote(&["b.rs"])).unwrap(),
        OverlayState::Diverged {
            files: vec!["a.rs".into()],
            base: base(&[("a.rs", "h1")]),
            tokens: tokens(&[("ta", &["a.rs"])]),
        }
    );
    assert_eq!(step(&writing, &OverlayEvent::CommitFailed).unwrap(), s);
}

/// Two checks of two parts, and two commits one after the other.
#[test]
fn two_checks_give_two_commits() {
    let s = run(&[
        changed("a.rs", "h1"),
        changed("b.rs", "h2"),
        checked("ta", &["a.rs"]),
        checked("tb", &["b.rs"]),
        start("ta"),
        wrote(&["a.rs"]),
    ]);
    // the one file that is left has its token, which names every file
    assert_eq!(s.word(), "checked");
    let writing = step(&s, &start("tb")).unwrap();
    assert_eq!(step(&writing, &wrote(&["b.rs"])).unwrap().word(), "ended");
}

#[test]
fn a_discard_of_a_part_keeps_the_rest() {
    let s = run(&[
        changed("a.rs", "h1"),
        changed("b.rs", "h2"),
        differs("a.rs"),
    ]);
    assert_eq!(
        step(&s, &released(&["a.rs"])).unwrap(),
        OverlayState::Open {
            changes: 2,
            base: base(&[("b.rs", "h2")]),
            tokens: Tokens::new(),
        }
    );
    // a release of every file is no release: `discarded` or `committed` says that
    assert!(step(&s, &released(&["a.rs", "b.rs"])).is_err());
    assert!(step(&s, &released(&[])).is_err());
}

#[test]
fn the_end_of_the_session_keeps_the_overlay_and_its_state() {
    let open = run(&[changed("a.rs", "h1")]);
    assert_eq!(step(&open, &OverlayEvent::SessionGone).unwrap(), open);
    let ended = step(&open, &OverlayEvent::Discarded).unwrap();
    assert!(step(&ended, &OverlayEvent::SessionGone).is_err());
}

#[test]
fn a_commit_needs_a_check_and_ends_the_overlay_for_good() {
    let open = run(&[changed("a.rs", "h1")]);
    let commit = OverlayEvent::Committed {
        commit: Some("abc".into()),
        written: base(&[("a.rs", "w")]),
        now: base(&[("a.rs", "w")]),
    };
    // a commit of nothing is no end
    assert_eq!(
        step(&open, &wrote(&[])),
        Err(Refused {
            state: "open",
            event: "committed"
        })
    );
    let done = step(&open, &checked("t", &["a.rs"])).unwrap();
    // the commit begins only from the check's own token, and takes no change while it writes
    assert!(step(&done, &start("other")).is_err());
    let writing = step(&done, &start("t")).unwrap();
    assert!(step(&writing, &changed("a.rs", "h")).is_err());
    assert!(step(&writing, &start("t")).is_err());
    assert_eq!(step(&writing, &OverlayEvent::CommitFailed).unwrap(), done);
    // a restart in the middle: open again, so a new check reads the disk
    assert_eq!(
        step(&writing, &OverlayEvent::Restart).unwrap(),
        OverlayState::Open {
            changes: 1,
            base: base(&[("a.rs", "h1")]),
            tokens: Tokens::new(),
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
    let open = run(&[changed("a.rs", "h1")]);
    let diverged = step(&open, &differs("a.rs")).unwrap();
    assert_eq!(
        diverged,
        OverlayState::Diverged {
            files: vec!["a.rs".into()],
            base: base(&[("a.rs", "h1")]),
            tokens: Tokens::new(),
        }
    );
    // a diverged overlay is not committed, and no check of the diverged file counts
    assert!(step(&diverged, &start("t")).is_err());
    assert!(step(&diverged, &checked("t", &["a.rs"])).is_err());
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
            base: base(&[("a.rs", "h9")]),
            tokens: Tokens::new(),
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
    let held = || (base(&[("a.rs", "h1")]), tokens(&[("t", &["a.rs"])]));
    let open = {
        let (base, tokens) = held();
        OverlayState::Open {
            changes: 2,
            base,
            tokens,
        }
    };
    let (checked_base, checked_tokens) = held();
    let (diverged_base, diverged_tokens) = held();
    let (writing_base, writing_tokens) = held();
    for s in [
        OverlayState::Empty,
        open,
        OverlayState::Checked {
            base: checked_base,
            tokens: checked_tokens,
        },
        OverlayState::Diverged {
            files: vec!["a.rs".into()],
            base: diverged_base,
            tokens: diverged_tokens,
        },
        OverlayState::Committing {
            token: "t".into(),
            base: writing_base,
            tokens: writing_tokens,
            diverged: vec!["b.rs".into()],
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

/// The rows of the installed version have one `token` and no `tokens`: that token is the one of every file of the base.
#[test]
fn a_row_of_the_version_with_one_token_reads() {
    let at_five = |paths: &[&str]| tokens(&[("t", paths)]);
    assert_eq!(
        from_json(r#"{"s":"checked","token":"t","at":5,"base":{"a.rs":"h1","b.rs":"h2"}}"#)
            .unwrap(),
        OverlayState::Checked {
            base: base(&[("a.rs", "h1"), ("b.rs", "h2")]),
            tokens: at_five(&["a.rs", "b.rs"]),
        }
    );
    let writing =
        from_json(r#"{"s":"committing","token":"t","at":5,"base":{"a.rs":"h1"}}"#).unwrap();
    assert_eq!(
        writing,
        OverlayState::Committing {
            token: "t".into(),
            base: base(&[("a.rs", "h1")]),
            tokens: at_five(&["a.rs"]),
            diverged: Vec::new(),
        }
    );
    assert_eq!(
        step(&writing, &OverlayEvent::Restart).unwrap().word(),
        "open"
    );
    assert_eq!(
        from_json(r#"{"s":"open","changes":1,"base":{"a.rs":"h1"}}"#).unwrap(),
        run(&[changed("a.rs", "h1")])
    );
    assert_eq!(
        from_json(r#"{"s":"diverged","files":["a.rs"],"base":{"a.rs":"h1"}}"#)
            .unwrap()
            .word(),
        "diverged"
    );
}

/// The files that STATE holds.
fn held(state: &OverlayState) -> Vec<String> {
    match state {
        OverlayState::Open { base, .. }
        | OverlayState::Checked { base, .. }
        | OverlayState::Committing { base, .. }
        | OverlayState::Diverged { base, .. } => base.keys().cloned().collect(),
        OverlayState::Empty | OverlayState::Ended { .. } => Vec::new(),
    }
}

fn event() -> impl Strategy<Value = OverlayEvent> {
    let path = prop::sample::select(vec!["a.rs", "b.rs"]);
    let part = prop::sample::select(vec![vec!["a.rs"], vec!["b.rs"], vec!["a.rs", "b.rs"]]);
    let token = prop::sample::select(vec!["t1", "t2"]);
    prop_oneof![
        4 => (path.clone(), prop::sample::select(vec!["h1", "h2"]))
            .prop_map(|(p, h)| changed(p, h)),
        3 => (token.clone(), part.clone()).prop_map(|(t, p)| checked(t, &p)),
        1 => path.clone().prop_map(differs),
        1 => Just(OverlayEvent::Rebased { base: base(&[("a.rs", "h9")]) }),
        2 => (part.clone(), prop::sample::select(vec!["w", "x"])).prop_map(|(p, now)| {
            let written: Vec<(&str, &str)> = p.iter().map(|p| (*p, "w")).collect();
            let now: Vec<(&str, &str)> = p.iter().map(|p| (*p, now)).collect();
            wrote_over(&written, &now)
        }),
        3 => token.prop_map(start),
        2 => part.prop_map(|p| released(&p)),
        1 => Just(OverlayEvent::CommitFailed),
        1 => Just(OverlayEvent::Discarded),
        2 => Just(OverlayEvent::SessionGone),
        2 => Just(OverlayEvent::Restart),
    ]
}

proptest! {
    /// Over any events, restarts included: a refused event changes nothing; a restart changes nothing but a commit that
    /// it cut off and is its own repeat; a diverged overlay names its files; each token names only files of the overlay;
    /// the end of the session changes no state; the end is final; and a discard ends every state that is not over.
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
                    prop_assert!(s.word() == "open" || s.word() == "diverged" || s.word() == "checked");
                } else {
                    prop_assert_eq!(&s, &was);
                }
                prop_assert_eq!(step(&s, &OverlayEvent::Restart).unwrap(), s.clone());
            }
            // a commit takes no file whose overlay text is another one than the written
            if let OverlayEvent::Committed { written, now, .. } = &ev {
                for (path, hash) in written {
                    if now.get(path) != Some(hash) && held(&was).contains(path) {
                        prop_assert!(held(&s).contains(path), "{was:?} {ev:?} {s:?}");
                    }
                }
            }
            if let OverlayState::Diverged { files, .. } = &s {
                prop_assert!(!files.is_empty());
            }
            if let OverlayState::Open { base, tokens, .. }
            | OverlayState::Checked { base, tokens }
            | OverlayState::Diverged { base, tokens, .. } = &s
            {
                prop_assert!(tokens.values().all(|t| t.paths.iter().all(|p| base.contains_key(p))), "{s:?}");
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

/// Where a new state stops the build, until it has a row in [`every_refusal_of_a_state_says_what_to_do`].
fn state_row(s: &OverlayState) -> usize {
    match s {
        OverlayState::Empty => 0,
        OverlayState::Open { .. } => 1,
        OverlayState::Checked { .. } => 2,
        OverlayState::Committing { .. } => 3,
        OverlayState::Diverged { .. } => 4,
        OverlayState::Ended { .. } => 5,
    }
}

/// An agent's call can meet each of these when the overlay changed while the call ran: each refusal is in words that say
/// what to do, never the names of a state and an event.
#[test]
fn every_refusal_of_a_state_says_what_to_do() {
    let open = run(&[changed("a.rs", "h1")]);
    let done = step(&open, &checked("t", &["a.rs"])).unwrap();
    let states = [
        OverlayState::Empty,
        open.clone(),
        done.clone(),
        step(&done, &start("t")).unwrap(),
        step(&open, &differs("a.rs")).unwrap(),
        step(&open, &OverlayEvent::Discarded).unwrap(),
    ];
    let events = [
        changed("a.rs", "h"),
        checked("u", &["a.rs"]),
        checked("u", &["gone.rs"]),
        differs("a.rs"),
        OverlayEvent::Rebased {
            base: base(&[("a.rs", "h2")]),
        },
        start("other"),
        OverlayEvent::CommitFailed,
        wrote(&[]),
        released(&[]),
        OverlayEvent::Discarded,
        OverlayEvent::SessionGone,
        OverlayEvent::Restart,
    ];
    for (row, s) in states.iter().enumerate() {
        assert_eq!(state_row(s), row);
        for ev in &events {
            let Err(refused) = step(s, ev) else {
                continue;
            };
            let said = refused.to_string();
            let words = match s {
                OverlayState::Committing { .. } => "call again",
                OverlayState::Ended { .. } | OverlayState::Empty => "`change`",
                OverlayState::Diverged { .. }
                    if matches!(
                        ev,
                        OverlayEvent::Checked { .. } | OverlayEvent::CommitStarted { .. }
                    ) =>
                {
                    "`tx check`"
                }
                _ => "call it again",
            };
            assert!(said.contains(words), "{s:?} x {ev:?}: {said}");
            assert!(!said.contains("does not take"), "{said}");
        }
    }
}
