//! test-pattern: pure (D): a folder record and an event in, a record out; no clock, no files. The rules of the
//! output-folder review (6.3 table, 6.6 restart table) and the property test over random event sequences (test 6).

use super::folder::*;
use proptest::prelude::*;

fn owner() -> Owner {
    Owner {
        stage: "compile".into(),
        share: "objects".into(),
        worktree: "w".into(),
    }
}

fn lend() -> Event {
    Event::Lend {
        owner: owner(),
        trim: Default::default(),
    }
}

fn release(source: Option<&str>) -> Event {
    Event::Release {
        worktree: "w".into(),
        source: source.map(String::from),
    }
}

fn step(f: &Folder, e: Event) -> Folder {
    transition(f, &e).unwrap_or_else(|err| panic!("{f:?} on {e:?}: {err}"))
}

/// A free folder built from source `s`.
fn built(s: &str) -> Folder {
    step(&step(&Folder::new(), lend()), release(Some(s)))
}

/// [D] The diagram's exits lead where it says: only an event with evidence makes a folder `Built`.
#[test]
fn a_folder_is_built_only_by_an_event_with_evidence() {
    let f = step(&Folder::new(), lend());
    assert_eq!(f.phase, Phase::Lent);
    assert_eq!(f.owner, owner());
    let ok = step(&f, release(Some("s1")));
    assert_eq!(ok.phase, Phase::Free);
    assert_eq!(
        ok.content,
        Content::Built {
            source: "s1".into()
        }
    );
    let none = step(&f, release(None));
    assert_eq!(
        none.content,
        Content::Unknown {
            why: Why::NoEvidence
        }
    );
    let unfinished = step(
        &f,
        Event::Unfinished {
            worktree: "w".into(),
        },
    );
    assert_eq!(
        unfinished.content,
        Content::Unknown {
            why: Why::NotFinished
        }
    );
}

/// [D] A prune or a merge is an intent first: the folder is `Changing` until it ends, and a failure leaves it unknown.
#[test]
fn a_change_ends_built_or_unknown_with_its_reason() {
    let f = built("s1");
    let p = step(&f, Event::PruneBegin);
    assert_eq!(p.phase, Phase::Changing(Op::Prune));
    assert_eq!(step(&p, Event::PruneEnd).content, f.content);
    assert_eq!(
        step(&p, Event::PruneFailed).content,
        Content::Unknown {
            why: Why::Interrupted(Op::Prune)
        }
    );
    let m = step(&f, Event::MergeBegin);
    assert_eq!(m.phase, Phase::Changing(Op::Merge));
    let end = step(
        &m,
        Event::MergeEnd {
            worktree: "w2".into(),
            source: Some("s2".into()),
        },
    );
    assert_eq!(
        end.content,
        Content::Built {
            source: "s2".into()
        }
    );
    assert_eq!(end.owner.worktree, "w2");
    assert_eq!(
        step(&m, Event::MergeFailed).content,
        Content::Unknown {
            why: Why::Interrupted(Op::Merge)
        }
    );
}

/// [D] A pass never plans a lent folder or one under a change.
#[test]
fn a_lent_or_changing_folder_is_never_planned() {
    let free = built("s1");
    assert!(free.plannable());
    step(&free, Event::Plan);
    for f in [
        step(&free, lend()),
        step(&free, Event::PruneBegin),
        step(&free, Event::MergeBegin),
    ] {
        assert!(!f.plannable());
        assert!(transition(&f, &Event::Plan).is_err(), "{:?}", f.phase);
    }
}

/// [D] Exits the diagram has not are refused: a second lend, a release of a free folder, an end with no begin.
#[test]
fn an_exit_the_diagram_has_not_is_refused() {
    let free = built("s1");
    let lent = step(&free, lend());
    assert!(transition(&lent, &lend()).is_err());
    for e in [
        release(Some("x")),
        Event::Unfinished {
            worktree: "w".into(),
        },
        Event::PruneEnd,
        Event::PruneFailed,
        Event::MergeFailed,
    ] {
        assert!(transition(&free, &e).is_err(), "{e:?}");
    }
    assert!(transition(&lent, &Event::PruneBegin).is_err());
    assert!(transition(&lent, &Event::MergeBegin).is_err());
}

/// [D] The restart table of 6.6: a lent folder with no live job is unknown (crashed), one a job still holds stays lent, a
/// prune in progress is interrupted, a merge in progress is interrupted too (the host trashes the folder), a free one stays.
#[test]
fn restart_follows_its_table_and_is_idempotent() {
    let free = built("s1");
    let lent = step(&free, lend());
    let dead = step(&lent, Event::Restart { hold_live: false });
    assert_eq!(dead.phase, Phase::Free);
    assert_eq!(dead.content, Content::Unknown { why: Why::Crashed });
    assert_eq!(step(&lent, Event::Restart { hold_live: true }), lent);
    let prune = step(&free, Event::PruneBegin);
    let r = step(&prune, Event::Restart { hold_live: false });
    assert_eq!(
        r.content,
        Content::Unknown {
            why: Why::Interrupted(Op::Prune)
        }
    );
    let merge = step(&free, Event::MergeBegin);
    let r = step(&merge, Event::Restart { hold_live: false });
    assert_eq!(
        r.content,
        Content::Unknown {
            why: Why::Interrupted(Op::Merge)
        }
    );
    assert_eq!(step(&free, Event::Restart { hold_live: false }), free);
}

/// [D] (the manager's condition 3) A folder whose source record is lost is unknown with a typed reason, never `Built`.
#[test]
fn a_lost_source_makes_the_folder_unknown() {
    let f = step(&built("s1"), Event::SourceLost);
    assert_eq!(
        f.content,
        Content::Unknown {
            why: Why::SourceLost
        }
    );
    assert!(f.content.source().is_none());
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        Just(lend()),
        Just(release(Some("s"))),
        Just(release(None)),
        Just(Event::Unfinished {
            worktree: "w".into()
        }),
        Just(Event::PruneBegin),
        Just(Event::PruneEnd),
        Just(Event::PruneFailed),
        Just(Event::MergeBegin),
        Just(Event::MergeEnd {
            worktree: "w".into(),
            source: Some("m".into())
        }),
        Just(Event::MergeEnd {
            worktree: "w".into(),
            source: None
        }),
        Just(Event::MergeFailed),
        Just(Event::SettleBegin),
        Just(Event::SettleEnd),
        Just(Event::Plan),
        Just(Event::SourceLost),
        any::<bool>().prop_map(|hold_live| Event::Restart { hold_live }),
    ]
}

proptest! {
    /// [D] Over random sequences (test 6): `Built` follows only an accepted event that carried a source; a lent or changing
    /// folder is never planned; a restart twice is a restart once; a stop (`Restart`, and `Unfinished` from `Lent`) is
    /// accepted from every phase.
    #[test]
    fn random_sequences_keep_the_rules(events in proptest::collection::vec(event(), 0..40)) {
        let mut f = Folder::new();
        for e in events {
            let before = f.clone();
            match transition(&f, &e) {
                Ok(next) => {
                    if let Content::Built { source } = &next.content {
                        let carried = matches!(&e, Event::Release { source: Some(s), .. } | Event::MergeEnd { source: Some(s), .. } if s == source);
                        prop_assert!(carried || next.content == before.content, "{before:?} on {e:?}");
                    }
                    f = next;
                }
                Err(_) => {
                    prop_assert_eq!(&f, &before);
                    if matches!(e, Event::Plan) {
                        prop_assert!(!before.plannable());
                    }
                }
            }
            let once = transition(&f, &Event::Restart { hold_live: false }).unwrap();
            let twice = transition(&once, &Event::Restart { hold_live: false }).unwrap();
            prop_assert_eq!(&once, &twice);
            prop_assert!(matches!(once.phase, Phase::Free | Phase::Lent | Phase::Settling));
            if f.phase == Phase::Lent {
                let stop = Event::Unfinished { worktree: "w".into() };
                prop_assert!(transition(&f, &stop).is_ok());
            }
        }
    }
}

/// [D] (the lend-walk change, 2026-12-19) A released folder is owed the walk that gives its files their write bits: it
/// is settling, never planned or lent, until the walk ends, and its content is as the release left it. A restart leaves the
/// walk owed (it changes modes only), twice the same.
#[test]
fn a_folder_owed_its_walk_is_settling_until_it_ends() {
    let free = built("s1");
    let s = step(&free, Event::SettleBegin);
    assert_eq!(s.phase, Phase::Settling);
    assert!(!s.plannable());
    assert!(transition(&s, &lend()).is_err());
    assert!(transition(&s, &Event::PruneBegin).is_err());
    assert_eq!(step(&s, Event::Restart { hold_live: false }), s);
    let e = step(&s, Event::SettleEnd);
    assert_eq!(e, free);
    assert!(transition(&free, &Event::SettleEnd).is_err());
    assert!(transition(&step(&free, lend()), &Event::SettleBegin).is_err());
}
