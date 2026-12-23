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

fn restart(hold_live: bool) -> Event {
    Event::Restart {
        hold_live,
        live_layers: vec![],
        rebooted: false,
    }
}

/// The restart of a machine that started again (its boot id changed); no `job-exec` lives.
fn reboot() -> Event {
    Event::Restart {
        hold_live: false,
        live_layers: vec![],
        rebooted: true,
    }
}

/// The end of a sync that the host began after it read F: the layers closed in F and its change count.
fn synced(f: &Folder) -> Event {
    Event::Synced {
        changes: f.changes,
        layers: f
            .layers
            .iter()
            .filter(|l| matches!(l.state, LayerState::Closed { .. }))
            .map(|l| l.id.clone())
            .collect(),
    }
}

fn open(id: &str) -> Event {
    Event::LayerOpen {
        id: id.into(),
        owner: owner(),
        over: None,
    }
}

/// A read-only view ID that stacks on the closed layer OVER (P6 B).
fn view(id: &str, over: &str) -> Event {
    Event::LayerOpen {
        id: id.into(),
        owner: owner(),
        over: Some(over.into()),
    }
}

/// The layer that the open layer ID stacks on, when it does.
fn over_of<'a>(f: &'a Folder, id: &str) -> Option<&'a str> {
    f.layers
        .iter()
        .find(|l| l.id == id)
        .and_then(|l| match &l.state {
            LayerState::Open { over, .. } => over.as_deref(),
            LayerState::Closed { .. } => None,
        })
}

fn close(id: &str, good: bool) -> Event {
    Event::LayerClose {
        id: id.into(),
        source: good.then(|| format!("s-{id}")),
        good,
        entries: 3,
    }
}

fn merge(id: &str) -> Event {
    Event::MergeBegin { id: id.into() }
}

/// A folder under a merge of its one good layer `l1`.
fn merging(f: &Folder) -> Folder {
    let f = step(&step(f, open("l1")), close("l1", true));
    step(&f, merge("l1"))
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
    let m = merging(&f);
    assert_eq!(m.phase, Phase::Changing(Op::Merge));
    let end = step(
        &m,
        Event::MergeEnd {
            worktree: "w2".into(),
            source: Some("s2".into()),
            rates: None,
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
        merging(&free),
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
    assert!(transition(&lent, &merge("l1")).is_err());
    assert!(transition(&free, &merge("l1")).is_err());
}

/// [D] The restart table of 6.6: a lent folder with no live job is unknown (crashed), one a job still holds stays lent, a
/// prune in progress is interrupted, a merge in progress stays as it is (it resumes from its record), a free one stays.
#[test]
fn restart_follows_its_table_and_is_idempotent() {
    let free = built("s1");
    let lent = step(&free, lend());
    let dead = step(&lent, restart(false));
    assert_eq!(dead.phase, Phase::Free);
    assert_eq!(dead.content, Content::Unknown { why: Why::Crashed });
    assert_eq!(step(&lent, restart(true)), lent);
    let prune = step(&free, Event::PruneBegin);
    let r = step(&prune, restart(false));
    assert_eq!(
        r.content,
        Content::Unknown {
            why: Why::Interrupted(Op::Prune)
        }
    );
    let merge = merging(&free);
    assert_eq!(step(&merge, restart(false)), merge, "the merge resumes");
    assert_eq!(step(&free, restart(false)), free);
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

fn layer_id() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("l1".to_string()),
        Just("l2".to_string()),
        Just("l3".to_string())
    ]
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
        layer_id().prop_map(|id| merge(&id)),
        layer_id().prop_map(|id| open(&id)),
        (layer_id(), layer_id()).prop_map(|(id, over)| view(&id, &over)),
        Just(Event::WriterWaits),
        (layer_id(), any::<bool>()).prop_map(|(id, good)| close(&id, good)),
        Just(Event::LayersDropped),
        Just(Event::MergeEnd {
            worktree: "w".into(),
            source: Some("m".into()),
            rates: None
        }),
        Just(Event::MergeEnd {
            worktree: "w".into(),
            source: None,
            rates: Some(crate::settle::MergeRates::default())
        }),
        layer_id().prop_map(|id| Event::MergeStep { id }),
        Just(Event::MergeFailed),
        Just(Event::SettleBegin),
        Just(Event::SettleEnd),
        Just(Event::Plan),
        Just(Event::SourceLost),
        (
            any::<bool>(),
            proptest::collection::vec(layer_id(), 0..3),
            any::<bool>()
        )
            .prop_map(|(hold_live, live_layers, rebooted)| Event::Restart {
                hold_live,
                live_layers,
                rebooted,
            }),
        (0u64..4, proptest::collection::vec(layer_id(), 0..3))
            .prop_map(|(changes, layers)| Event::Synced { changes, layers }),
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
            let once = transition(&f, &restart(false)).unwrap();
            let twice = transition(&once, &restart(false)).unwrap();
            prop_assert_eq!(&once, &twice);
            // a reboot leaves a folder that goes, or one of which every file is covered
            let on = transition(&f, &reboot()).unwrap();
            prop_assert!(on.is_lost() || (!on.lost_to_reboot() && on.known_durable()), "{f:?}: {on:?}");
            prop_assert!(matches!(once.phase, Phase::Free | Phase::Lent | Phase::Settling | Phase::Shared | Phase::Changing(Op::Merge)));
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
    assert_eq!(step(&s, restart(false)), s);
    let e = step(&s, Event::SettleEnd);
    assert_eq!(e, free);
    assert!(transition(&free, &Event::SettleEnd).is_err());
    assert!(transition(&step(&free, lend()), &Event::SettleBegin).is_err());
}

fn layer_ids(f: &Folder) -> Vec<&str> {
    f.layers.iter().map(|l| l.id.as_str()).collect()
}

fn is_open(f: &Folder, id: &str) -> bool {
    f.layers
        .iter()
        .any(|l| l.id == id && matches!(l.state, LayerState::Open { .. }))
}

/// [D] (10.1) A layer takes a free or a shared folder; the folder's content is not touched; a second layer joins the
/// first; a layer closes once, and a closed layer goes behind the open ones, in the order they closed.
#[test]
fn layers_open_over_a_folder_and_close_in_order() {
    let free = built("s1");
    let one = step(&free, open("l1"));
    assert_eq!(one.phase, Phase::Shared);
    assert_eq!(one.content, free.content, "a layer changes no content");
    assert_eq!(one.owner, owner());
    assert!(!one.plannable());
    let two = step(&one, open("l2"));
    assert_eq!(layer_ids(&two), ["l1", "l2"]);
    assert!(transition(&two, &open("l2")).is_err(), "a layer opens once");
    let three = step(&two, open("l3"));
    let closed = step(&three, close("l1", true));
    assert_eq!(
        layer_ids(&closed),
        ["l2", "l3", "l1"],
        "closed layers go last"
    );
    assert!(is_open(&closed, "l2") && !is_open(&closed, "l1"));
    let later = step(&closed, close("l2", false));
    assert_eq!(layer_ids(&later), ["l3", "l1", "l2"]);
    assert!(
        transition(&later, &close("l2", true)).is_err(),
        "a closed layer closes once"
    );
    assert!(
        transition(&later, &close("l9", true)).is_err(),
        "no such layer"
    );
    assert!(transition(&free, &close("l1", true)).is_err());
}

/// [D] (10.1, 10.5 test 2) A merge never starts while a layer is open, never merges a layer that is not good, and merges
/// only the newest good layer by close order; its end clears the layers and records the job's source.
#[test]
fn a_merge_starts_only_for_the_newest_good_closed_layer_when_none_is_open() {
    let f = step(
        &step(&step(&built("s1"), open("l1")), open("l2")),
        open("l3"),
    );
    let f = step(&f, close("l1", true));
    assert!(transition(&f, &merge("l1")).is_err(), "l2 and l3 are open");
    let f = step(&f, close("l2", false));
    assert!(transition(&f, &merge("l2")).is_err(), "l2 is not good");
    let f = step(&f, close("l3", true));
    assert!(transition(&f, &merge("l1")).is_err(), "l3 closed after l1");
    let m = step(&f, merge("l3"));
    assert_eq!(m.phase, Phase::Changing(Op::Merge));
    assert_eq!(m.layers.len(), 3, "the layers stay until the merge ends");
    assert!(!m.plannable());
    let end = step(
        &m,
        Event::MergeEnd {
            worktree: "w".into(),
            source: Some("s-l3".into()),
            rates: None,
        },
    );
    assert_eq!(end.phase, Phase::Settling, "the end owes the walk");
    assert!(end.layers.is_empty());
    assert_eq!(
        end.content,
        Content::Built {
            source: "s-l3".into()
        }
    );
    let failed = step(&m, Event::MergeFailed);
    assert!(failed.layers.is_empty());
}

/// [D] (10.1) With no layer open and none good, the layers are dropped and the lower is as it was; not while one is open
/// or one is good.
#[test]
fn layers_are_dropped_only_when_none_is_open_and_none_is_good() {
    let base = built("s1");
    let f = step(&step(&base, open("l1")), open("l2"));
    assert!(transition(&f, &Event::LayersDropped).is_err(), "open");
    let f = step(&f, close("l1", false));
    assert!(transition(&f, &Event::LayersDropped).is_err(), "l2 is open");
    let f = step(&f, close("l2", false));
    let dropped = step(&f, Event::LayersDropped);
    assert_eq!(
        dropped, base,
        "the folder is as it was, free, with no layer"
    );
    let good = step(&step(&base, open("l1")), close("l1", true));
    assert!(
        transition(&good, &Event::LayersDropped).is_err(),
        "l1 is good"
    );
}

/// [D] (10.2, 10.5 test 5) A folder with a good layer closed takes no new layer, whatever else is open: the merge is not
/// kept away by jobs that overlap.
#[test]
fn a_folder_with_a_good_closed_layer_takes_no_new_layer() {
    let f = step(&step(&built("s1"), open("l1")), open("l2"));
    assert!(!f.merge_waiting());
    let f = step(&f, close("l1", true));
    assert!(f.merge_waiting());
    let err = transition(&f, &open("l3")).unwrap_err().to_string();
    assert!(err.contains("merge-waiting"), "{err}");
    let bad = step(&step(&built("s1"), open("l1")), close("l1", false));
    assert!(
        !bad.merge_waiting(),
        "a layer that is not good keeps nobody waiting"
    );
    assert!(transition(&bad, &open("l2")).is_ok());
    let m = step(&f, close("l2", false));
    let m = step(&m, merge("l1"));
    assert!(!m.merge_waiting(), "a merging folder is not shared");
}

/// [D] (P6 B) While the folder waits for the merge of its good layer, a read-only view stacks on that layer: it opens with
/// `over` named, and the merge waits for it, as for any open layer. A view over a layer that is not closed and good is
/// refused; a plain layer is still refused (merge-waiting). The view's close leaves the merge to begin.
#[test]
fn a_view_stacks_on_the_closed_good_layer_while_its_merge_waits() {
    let f = step(&step(&built("s1"), open("l1")), close("l1", true));
    assert_eq!(f.view_stack().map(|l| l.id.as_str()), Some("l1"));
    let v = step(&f, view("l2", "l1"));
    assert_eq!(v.phase, Phase::Shared);
    assert_eq!(over_of(&v, "l2"), Some("l1"));
    assert_eq!(v.content, f.content, "a view changes no content");
    assert!(transition(&v, &merge("l1")).is_err(), "the view is open");
    assert!(
        transition(&f, &open("l3")).is_err(),
        "a writer's layer waits"
    );
    let bad = step(&step(&built("s1"), open("l1")), close("l1", false));
    assert!(
        transition(&bad, &view("l2", "l1")).is_err(),
        "l1 is not good"
    );
    assert!(transition(&v, &view("l3", "l2")).is_err(), "l2 is open");
    assert!(transition(&f, &view("l3", "l9")).is_err(), "no such layer");
    let two = step(&v, view("l3", "l1"));
    let done = step(&step(&two, close("l2", false)), close("l3", false));
    assert_eq!(done.newest_good().map(|l| l.id.as_str()), Some("l1"));
    assert!(transition(&done, &merge("l1")).is_ok(), "the views closed");
}

/// [D] (P6 B, writers first) A writer that waits for the merge stops new views: the merge begins when the open views end,
/// so views never starve it. The merge's begin clears the wait; a restart does too (the writer asks again). A writer can
/// wait only for a waiting merge.
#[test]
fn a_waiting_writer_stops_new_views_and_the_merge_follows_the_open_ones() {
    let f = step(&step(&built("s1"), open("l1")), close("l1", true));
    assert!(
        transition(&built("s1"), &Event::WriterWaits).is_err(),
        "no merge waits"
    );
    let v = step(&f, view("l2", "l1"));
    let w = step(&v, Event::WriterWaits);
    assert!(w.writer_waits);
    assert_eq!(w.view_stack(), None);
    let err = transition(&w, &view("l3", "l1")).unwrap_err().to_string();
    assert!(err.contains("writer"), "{err}");
    let closed = step(&w, close("l2", false));
    let m = step(&closed, merge("l1"));
    assert!(
        !m.writer_waits,
        "the merge begins: the writer's wait is over"
    );
    let r = step(&step(&f, Event::WriterWaits), restart(false));
    assert!(!r.writer_waits, "a restart forgets the waiting writer");
    assert_eq!(r.view_stack().map(|l| l.id.as_str()), Some("l1"));
}

/// [D] A shared folder is refused every event of another phase: a lend, a walk, a prune, a plan, a release.
#[test]
fn a_shared_folder_takes_no_lend_walk_prune_or_plan() {
    let f = step(&built("s1"), open("l1"));
    for e in [
        lend(),
        release(Some("x")),
        Event::SettleBegin,
        Event::PruneBegin,
        Event::Plan,
        Event::MergeFailed,
        Event::PruneEnd,
    ] {
        assert!(transition(&f, &e).is_err(), "{e:?}");
    }
    assert!(transition(&step(&f, close("l1", true)), &Event::Plan).is_err());
}

/// [D] (10.3) The restart of a shared folder: an open layer no `job-exec` holds closes as not good, one a `job-exec` holds
/// stays open; then no layer open and none good: the layers are dropped (the lower stays `Built`); no layer open and one
/// good: the folder stays shared with its good layer, waiting for the merge. A restart twice is a restart once.
#[test]
fn restart_ends_the_layers_no_job_holds() {
    let base = built("s1");
    let f = step(&step(&base, open("l1")), open("l2"));
    let live = Event::Restart {
        hold_live: false,
        live_layers: vec!["l2".into()],
        rebooted: false,
    };
    let r = step(&f, live.clone());
    assert!(is_open(&r, "l2") && !is_open(&r, "l1"));
    assert_eq!(r.phase, Phase::Shared);
    assert_eq!(step(&r, live), r);
    let dead = step(&f, restart(false));
    assert_eq!(dead, base, "no live layer, none good: dropped, as it was");
    let g = step(&f, close("l1", true));
    let g = step(&g, restart(false));
    assert_eq!(g.phase, Phase::Shared, "a good layer waits for its merge");
    assert!(g.merge_waiting());
    assert_eq!(layer_ids(&g), ["l2", "l1"], "l2 closed as not good");
    assert_eq!(g.newest_good().map(|l| l.id.as_str()), Some("l1"));
    assert_eq!(step(&g, restart(false)), g);
    assert!(transition(&g, &merge("l1")).is_ok());
}

/// [D] (the settle scheduler, resumable chain merges) A writer's layer stacked on a good closed layer keeps its `over`
/// when it closes, so the newest good layer's chain is both, bottom first; the merge moves the chain one `merge-step` a
/// layer from the bottom (never the top, never out of order), a restart keeps the merge where it was, and its end
/// writes the folder's rates.
#[test]
fn a_merge_moves_its_chain_from_the_bottom_and_resumes() {
    let f = step(&built("s1"), open("l1"));
    let f = step(&f, close("l1", true));
    let f = step(&f, view("l2", "l1"));
    let f = step(&f, close("l2", true));
    assert_eq!(f.chain("l2"), ["l1", "l2"]);
    assert_eq!(f.depth(), 2);
    assert_eq!(f.chain_entries(), 6);
    let m = step(&f, merge("l2"));
    assert_eq!(m.merge.as_deref(), Some("l2"));
    let step_of = |id: &str| Event::MergeStep { id: id.into() };
    assert!(transition(&m, &step_of("l2")).is_err(), "never the top");
    let s = step(&m, step_of("l1"));
    assert_eq!(layer_ids(&s), ["l2"]);
    assert_eq!(s.chain("l2"), ["l2"], "l2 stands on the folder alone");
    assert!(transition(&s, &step_of("l2")).is_err());
    assert_eq!(step(&s, restart(false)), s, "a restart keeps the merge");
    let rates = crate::settle::MergeRates::default().learned(
        &[(
            "rename".to_string(),
            crate::settle::CallTally { n: 4, s: 0.4 },
        )]
        .into_iter()
        .collect(),
        2,
    );
    let end = step(
        &s,
        Event::MergeEnd {
            worktree: "w".into(),
            source: Some("s-l2".into()),
            rates: Some(rates.clone()),
        },
    );
    // one record for both: a crash or an error between two records would lend a folder with read-only files
    assert_eq!(end.phase, Phase::Settling, "the end owes the walk");
    assert_eq!(end.merge, None);
    assert_eq!(end.rates, Some(rates));
}

/// The folder drained to `Free` by the events a host sends: every open layer closes, then a merge or a drop.
fn drain(mut f: Folder) -> Folder {
    for _ in 0..16 {
        let next = match f.phase {
            Phase::Free => return f,
            Phase::Lent => Event::Unfinished {
                worktree: "w".into(),
            },
            Phase::Settling => Event::SettleEnd,
            Phase::Changing(Op::Prune) => Event::PruneEnd,
            Phase::Changing(Op::Merge) => Event::MergeEnd {
                worktree: "w".into(),
                source: None,
                rates: None,
            },
            Phase::Shared => {
                if let Some(l) = f
                    .layers
                    .iter()
                    .find(|l| matches!(l.state, LayerState::Open { .. }))
                {
                    close(&l.id, false)
                } else if let Some(l) = f
                    .layers
                    .iter()
                    .rev()
                    .find(|l| matches!(l.state, LayerState::Closed { good: true, .. }))
                {
                    merge(&l.id)
                } else {
                    Event::LayersDropped
                }
            }
        };
        f = transition(&f, &next).unwrap_or_else(|e| panic!("{f:?} on {next:?}: {e}"));
    }
    panic!("the folder did not reach Free: {f:?}");
}

proptest! {
    /// [D] (10.5 test 4) Over random events, restarts included: layers exist only under `Shared` and a merge; a good closed
    /// layer is always merged (the merge of the newest one is accepted once none is open); no layer opens while one waits for
    /// its merge; the content changes only by an event that carries it; a plan is refused while a layer exists; every folder
    /// reaches `Free`.
    #[test]
    fn random_layer_sequences_reach_the_merge_and_free(events in proptest::collection::vec(event(), 0..60)) {
        let mut f = Folder::new();
        for e in events {
            let before = f.clone();
            if let Ok(next) = transition(&f, &e) {
                if matches!(e, Event::LayerOpen { .. } | Event::LayerClose { .. } | Event::LayersDropped | Event::MergeBegin { .. }) {
                    prop_assert_eq!(&next.content, &before.content, "{:?} on {:?}", before, e);
                }
                f = next;
            } else {
                prop_assert_eq!(&f, &before);
                if let Event::LayerOpen { id, over, .. } = &e && before.phase == Phase::Shared {
                    // refused for a reason: a layer of that name exists; a plain layer while the merge waits; a view while a
                    // writer waits, or over a layer that is not closed and good
                    let named = before.layers.iter().any(|l| l.id == *id);
                    let why = match over {
                        None => before.merge_waiting(),
                        Some(o) => before.writer_waits
                            || !before.layers.iter().any(|l| l.id == *o && matches!(l.state, LayerState::Closed { good: true, .. })),
                    };
                    prop_assert!(named || why, "{:?} on {:?}", before, e);
                }
            }
            prop_assert!(f.layers.is_empty() || matches!(f.phase, Phase::Shared | Phase::Changing(Op::Merge)));
            if f.phase == Phase::Shared {
                let none_open = !f.layers.iter().any(|l| matches!(l.state, LayerState::Open { .. }));
                let newest = f.layers.iter().rev().find(|l| matches!(l.state, LayerState::Closed { good: true, .. }));
                prop_assert_eq!(f.merge_waiting(), newest.is_some());
                if none_open && let Some(l) = newest {
                    prop_assert!(transition(&f, &merge(&l.id)).is_ok(), "a good layer always reaches MergeBegin: {:?}", f);
                }
                if f.merge_waiting() {
                    prop_assert!(transition(&f, &open("l9")).is_err());
                }
                // P6 B: a view stacks on the merge's layer unless a writer waits; then none does (writers first)
                match f.view_stack() {
                    Some(l) => {
                        prop_assert!(!f.writer_waits);
                        prop_assert!(transition(&f, &view("l9", &l.id)).is_ok(), "a view stacks: {:?}", f);
                    }
                    None => prop_assert!(!f.merge_waiting() || f.writer_waits, "{:?}", f),
                }
            }
            // a layer a view stacks on is closed, good and in place for as long as the view is open: no merge moves it and
            // no drop removes it
            for l in &f.layers {
                if let LayerState::Open { over: Some(o), .. } = &l.state {
                    prop_assert_eq!(f.phase, Phase::Shared);
                    prop_assert!(f.layers.iter().any(|k| k.id == *o && matches!(k.state, LayerState::Closed { good: true, .. })), "{:?}", f);
                }
            }
            prop_assert!(!f.writer_waits || f.merge_waiting(), "a writer waits only for a waiting merge: {:?}", f);
            if !f.layers.is_empty() {
                prop_assert!(transition(&f, &Event::Plan).is_err());
                prop_assert!(!f.plannable());
            }
            let once = transition(&f, &restart(false)).unwrap();
            prop_assert_eq!(&once, &transition(&once, &restart(false)).unwrap());
            prop_assert_eq!(drain(f.clone()).phase, Phase::Free);
        }
    }
}

/// [D] (the reboot rule, 2026-12-22: "known durable") After a reboot, a folder whose own files and closed layers a sync
/// covered stays as it was; a layer that no sync covered goes with the layers over it, because a file written before the reboot
/// may be empty or short, and the covered files under it stay a build. A restart of the runner alone changes nothing of it.
#[test]
fn a_reboot_drops_the_layers_that_no_sync_covered_and_keeps_the_covered_folder() {
    let f = step(&built("s1"), open("l1"));
    let f = step(&f, close("l1", true));
    let covered = step(&f, synced(&f));
    assert!(covered.durable.data, "the folder's files are covered");
    assert_eq!(covered.durable.layers, ["l1"]);
    let kept = step(&covered, reboot());
    assert_eq!(
        kept.content,
        Content::Built {
            source: "s1".into()
        }
    );
    assert_eq!(
        layer_ids(&kept),
        ["l1"],
        "a covered layer waits for its merge"
    );

    // a second layer closes after the sync: no sync covers it
    let g = step(&step(&covered, view("l2", "l1")), close("l2", true));
    let kept = step(&g, reboot());
    assert_eq!(kept.content, covered.content, "the covered files stay");
    assert_eq!(
        (layer_ids(&kept), kept.phase),
        (vec!["l1"], Phase::Shared),
        "the uncovered layer goes"
    );
    assert_eq!(
        step(&g, restart(false)).layers.len(),
        2,
        "no reboot: as it was"
    );
    // the only layer is not covered: the folder is as it was before it
    let one = step(&built("s1"), synced(&built("s1")));
    let one = step(&step(&one, open("l1")), close("l1", true));
    let kept = step(&one, reboot());
    assert_eq!(
        (kept.content, kept.phase, kept.layers.len()),
        (covered.content, Phase::Free, 0)
    );
}

/// [D] (power loss, 2026-12-23) The files of a folder that no sync covered are lost with a reboot, also where the record says
/// already that nothing is known of them (a job held the folder, or its job did not end well), and where a merge moved files of
/// an uncovered layer into it.
#[test]
fn a_reboot_loses_each_folder_whose_own_files_no_sync_covered() {
    let lost = Content::Unknown { why: Why::Reboot };
    let half = step(&step(&built("s1"), lend()), restart(false));
    assert_eq!(half.content, Content::Unknown { why: Why::Crashed });
    assert_eq!(step(&half, reboot()).content, lost, "nothing known in it");
    let held = step(&built("s1"), lend());
    assert_eq!(step(&held, reboot()).content, lost, "a job held it");
    let base = step(&built("s1"), synced(&built("s1")));
    let f = step(&step(&base, open("l1")), close("l1", true));
    let moving = step(&f, merge("l1"));
    assert_eq!(step(&moving, reboot()).content, lost, "a merge moved them");
    // the same end after a second power loss before the folder went
    let once = step(&held, reboot());
    assert_eq!(step(&once, reboot()).content, lost);
}

/// [D] (the reboot rule) A sync in a quiet band marks only what the host read before it began: a layer that closed later,
/// or a change of the folder's own files since (a release, a merge), is not covered.
#[test]
fn a_quiet_sync_marks_only_what_closed_before_it() {
    let f = step(&built("s1"), open("l1"));
    let f = step(&step(&f, close("l1", true)), view("l2", "l1"));
    let look = synced(&f);
    let f = step(&f, close("l2", true));
    let after = step(&f, look);
    assert_eq!(after.durable.layers, ["l1"], "l2 closed after the look");
    assert!(after.durable.data);

    // a release after the look: the folder's files changed, so the old look does not cover them
    let h = built("s1");
    let look = synced(&h);
    let h = step(&step(&h, lend()), release(Some("s2")));
    assert!(!step(&h, look).durable.data, "a change since the look");
    // a change clears what was covered
    let c = step(&built("s1"), synced(&built("s1")));
    assert!(c.durable.data);
    assert!(!step(&step(&c, lend()), release(Some("s2"))).durable.data);
}

/// [D] (the reboot rule) A sync that began after every layer closed (the settle's quiet-band sync) covers every closed
/// layer and the folder's files in the same transition: a reboot after it keeps the folder whole.
#[test]
fn an_orderly_stop_marks_every_closed_layer() {
    let f = step(&built("s1"), open("l1"));
    let f = step(&step(&f, close("l1", true)), view("l2", "l1"));
    let f = step(&f, close("l2", true));
    let stopped = step(&f, synced(&f));
    assert_eq!(stopped.durable.layers, ["l1", "l2"]);
    assert!(stopped.durable.data);
    let kept = step(&stopped, reboot());
    assert_eq!(layer_ids(&kept), ["l1", "l2"]);
    assert_eq!(
        kept.content,
        Content::Built {
            source: "s1".into()
        }
    );
}

/// [D] Two jobs ran at once in layers over one folder, and a third stacked on the last of them: the merge of the third takes
/// its chain, and the first job's good layer is left out. A layer that is not good is no loss and is not named.
#[test]
fn a_merge_names_the_good_layers_it_leaves_out() {
    let mut f = built("s1");
    for id in ["l1", "l2", "l3"] {
        f = step(&f, open(id));
    }
    for (id, good) in [("l1", true), ("l3", false), ("l2", true)] {
        f = step(&f, close(id, good));
    }
    assert_eq!(f.left_out("l2"), ["l1"], "l3 is not good");
    let f = step(&step(&f, view("l4", "l2")), close("l4", true));
    assert_eq!(f.chain("l4"), ["l2", "l4"]);
    assert_eq!(f.left_out("l4"), ["l1"], "l2 is in the chain");
}

/// [D] (the desktop, 2026-12-23: "14 item(s) finished after a restart", with no name) What a restart took from a folder, in
/// words: its build with the reason, and each layer that went or whose job is gone. A restart that took nothing says nothing.
#[test]
fn a_restart_says_what_it_dropped_from_a_folder() {
    let said = |f: &Folder, e: Event| f.dropped(&step(f, e));
    let clean = built("s1");
    assert_eq!(said(&clean, restart(false)), None);
    let lent = step(&clean, lend());
    assert_eq!(
        said(&lent, restart(false)).as_deref(),
        Some("its content is not known now (the runner stopped while a job held it)")
    );
    assert_eq!(said(&lent, restart(true)), None, "its job lives");
    let mut f = step(&clean, synced(&clean));
    for id in ["l1", "l2"] {
        f = step(&f, open(id));
    }
    let f = step(&f, close("l1", true));
    assert_eq!(
        said(&f, restart(false)).as_deref(),
        Some("layer l2 (its job is gone)")
    );
    assert_eq!(
        said(&f, reboot()).as_deref(),
        Some("layer l2 (its job is gone), layer l1 (no sync covered it)"),
        "the folder's own files are covered; the record keeps a closed layer after the open ones"
    );
    assert_eq!(
        said(&clean, reboot()).as_deref(),
        Some(
            "its content is not known now (the machine started again before its files were known durable)"
        )
    );
}

/// [D] A merge moves the files of its layers while a sync reads them, so the sync can miss a file. The record takes nothing
/// from a sync that a merge call overtook: not at the merge's begin, and not when an interrupted merge goes on. A sync of a
/// merge that stands still covers the folder and its layers.
#[test]
fn a_sync_that_a_merge_overtook_covers_nothing_of_the_folder() {
    let layered = step(&step(&built("s1"), open("l1")), close("l1", true));
    let covered = |f: &Folder| (f.durable.data, f.durable.layers.clone());
    let merging = step(&layered, merge("l1"));
    let overtaken = step(&merging, synced(&layered));
    assert_eq!(
        covered(&overtaken),
        covered(&merging),
        "the merge began while the sync read the folder"
    );
    assert!(!overtaken.known_durable());
    let again = transition(&merging, &merge("l1"));
    assert!(again.is_ok(), "an interrupted merge goes on: {again:?}");
    let again = again.unwrap();
    let overtaken = step(&again, synced(&merging));
    assert_eq!(covered(&overtaken), covered(&again), "the merge went on");
    assert!(transition(&merging, &merge("l2")).is_err());
    let still = step(&merging, synced(&merging));
    assert!(still.known_durable(), "{still:?}");
    assert!(!still.lost_to_reboot());
}

/// [D] The begin of a merge moves no file yet: what a sync covered of the folder's own files stays covered, and a folder
/// that never held a file has nothing to lose.
#[test]
fn a_merges_begin_uncovers_nothing() {
    let clean = built("s1");
    let clean = step(&clean, synced(&clean));
    for base in [Folder::new(), clean] {
        let f = step(&step(&base, open("l1")), close("l1", true));
        let f = step(&f, synced(&f));
        let f = step(&f, merge("l1"));
        assert!(f.known_durable() && !f.lost_to_reboot(), "{f:?}");
    }
}
