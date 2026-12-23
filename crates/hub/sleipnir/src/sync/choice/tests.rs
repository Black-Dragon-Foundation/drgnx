//! test-pattern: pure (D and P): the choice over folders given as values, no files and no clock.

use super::*;
use proptest::prelude::*;

const KINDS: [LeaseKind; 2] = [LeaseKind::Keep, LeaseKind::Scratch];

/// A folder of another stage of the job's share, free, with the sources of S (distance, how it is reached).
fn of_share(place: Place, s: &[(usize, When)]) -> Folder {
    Folder {
        mine: false,
        unclaimed: false,
        same_share: true,
        same_worktree: false,
        seq: 1,
        place,
        sources: s
            .iter()
            .map(|&(distance, when)| Source { distance, when })
            .collect(),
    }
}

/// A folder of the job's own stage.
fn own(place: Place, s: &[(usize, When)]) -> Folder {
    Folder {
        mine: true,
        ..of_share(place, s)
    }
}

/// A folder of another share and another stage.
fn stranger(place: Place, s: &[(usize, When)]) -> Folder {
    Folder {
        same_share: false,
        ..of_share(place, s)
    }
}

/// A folder that no stage claimed.
fn unclaimed(seq: u64, s: &[(usize, When)]) -> Folder {
    Folder {
        unclaimed: true,
        seq,
        ..stranger(Place::Now, s)
    }
}

fn used(folder: usize, source: usize) -> Decision {
    Decision::Use { folder, source }
}

// [D] (desktop, 2026-12-22: `nextest` took a free folder 281 files away while `build`'s layer of its tree waited for its
// merge, and compiled everything again) The closest source that is now wins, a folder's files or a closed layer; an equally
// close folder of the job's own is taken before a stack.
#[test]
fn the_closest_source_wins_free_or_closed() {
    for kind in KINDS {
        let mine = own(Place::Now, &[(281, When::Files)]);
        let near = of_share(Place::Soon, &[(0, When::Stack)]);
        assert_eq!(
            decide(kind, true, &[mine.clone(), near]),
            used(1, 0),
            "{kind:?}"
        );
        let level = of_share(Place::Soon, &[(281, When::Stack)]);
        assert_eq!(
            decide(kind, true, &[level, mine]),
            used(1, 0),
            "{kind:?}: no closer: its own folder"
        );
        let two = of_share(Place::Soon, &[(3, When::Stack), (1, When::Stack)]);
        assert_eq!(
            decide(kind, true, &[two]),
            used(0, 1),
            "{kind:?}: the closest of the folder's layers"
        );
    }
}

// [D] (the manager, 2026-12-22: a merge can cost more than a small compile) A source that is soon is waited for when it is
// the build of the job's own tree; else the closest source that is now wins, however far.
#[test]
fn a_job_waits_for_a_source_only_for_the_build_of_its_own_tree() {
    for kind in KINDS {
        let mine = own(Place::Now, &[(3, When::Files)]);
        let soon = |d| of_share(Place::Soon, &[(d, When::Soon)]);
        assert_eq!(
            decide(kind, true, &[mine.clone(), soon(2)]),
            used(0, 0),
            "{kind:?}"
        );
        assert_eq!(
            decide(kind, true, &[mine.clone(), soon(0)]),
            Decision::Wait(1),
            "{kind:?}"
        );
        let stack = of_share(Place::Soon, &[(2, When::Stack)]);
        assert_eq!(
            decide(kind, true, &[soon(1), stack]),
            used(1, 0),
            "{kind:?}: a stack now, before a wait for another tree"
        );
        let same = own(Place::Now, &[(0, When::Files)]);
        assert_eq!(
            decide(kind, true, &[soon(0), same]),
            used(1, 0),
            "{kind:?}: no wait for what is here"
        );
    }
}

// [D] (desktop, 2026-12-22, the c56 and c57 gates: 6 of 18 conformance shards started empty while `build`'s folder merged or
// owed its walk, and compiled 701 to 1,114 crates again) With nothing now, a job of either kind waits for the source of its
// share that is soon, whatever its distance; it never starts empty and takes no unclaimed folder.
#[test]
fn a_job_never_starts_empty_while_its_shares_build_comes_soon() {
    for kind in KINDS {
        for d in [0, 7] {
            let soon = of_share(Place::Soon, &[(d, When::Soon)]);
            let others = [
                stranger(Place::Now, &[(0, When::Files)]),
                unclaimed(1, &[(0, When::Files)]),
                soon,
            ];
            assert_eq!(
                decide(kind, true, &others),
                Decision::Wait(2),
                "{kind:?} at {d}"
            );
            assert_eq!(
                decide(kind, true, &others[..1]),
                Decision::Empty(None),
                "{kind:?}: no source of the share at all"
            );
        }
    }
}

// [D] The stage's own old folder does not win over the folder that built this tree for the same share; with no room for one
// more folder it does, because the job has no other place. A stack needs no room.
#[test]
fn with_no_room_a_keep_job_uses_its_own_folder_or_a_stack() {
    let folders = [
        own(Place::Now, &[(40, When::Files)]),
        of_share(Place::Now, &[(0, When::Files)]),
    ];
    for kind in KINDS {
        assert_eq!(decide(kind, true, &folders), used(1, 0), "{kind:?}");
    }
    assert_eq!(decide(LeaseKind::Keep, false, &folders), used(0, 0));
    assert_eq!(
        decide(LeaseKind::Scratch, false, &folders),
        used(1, 0),
        "a scratch needs no place"
    );
    let stack = [
        own(Place::Now, &[(40, When::Files)]),
        of_share(Place::Soon, &[(0, When::Stack)]),
    ];
    assert_eq!(decide(LeaseKind::Keep, false, &stack), used(1, 0));
}

// [D] (manager, 2026-12-23) A folder that takes a job and holds nothing for it (no stage claimed it, or it is the stage's own
// and nothing says what is in it) is a place for a copy: with no room for one more folder the job starts from the source of
// its share or stage in that place, or waits for one that is soon, and never starts empty beside it.
#[test]
fn with_no_room_a_folder_that_holds_nothing_for_the_job_is_a_place_for_a_copy() {
    let held = own(Place::Held, &[(0, When::Files)]);
    let build = of_share(Place::Now, &[(0, When::Files)]);
    let merging = of_share(Place::Soon, &[(3, When::Soon)]);
    for spare in [unclaimed(1, &[]), own(Place::Now, &[])] {
        for (source, want) in [
            (held.clone(), used(1, 0)),
            (build.clone(), used(1, 0)),
            (merging.clone(), Decision::Wait(1)),
        ] {
            let folders = [spare.clone(), source];
            assert_eq!(
                decide(LeaseKind::Keep, false, &folders),
                want,
                "{folders:?}"
            );
        }
    }
}

// [D] With no room and each folder of its own held, a `Keep` job waits for a job's end; one whose own folder comes soon
// waits for that folder. A source of the share that needs a new folder helps neither.
#[test]
fn a_keep_job_with_no_place_is_busy_or_waits_for_its_own_folder() {
    let build = of_share(Place::Now, &[(0, When::Files)]);
    let held = own(Place::Held, &[]);
    assert_eq!(
        decide(LeaseKind::Keep, false, &[held, build.clone()]),
        Decision::Busy
    );
    let merging = own(Place::Soon, &[(9, When::Soon)]);
    assert_eq!(
        decide(LeaseKind::Keep, false, &[merging, build]),
        Decision::Wait(0)
    );
}

// [D] An own folder with nothing known in it is a place and no source: the job takes it when no source is there for it, waits
// for it when its walk is owed (a new folder would lose what is in it), and starts from its share's build before it. A
// scratch views no such folder.
#[test]
fn a_folder_of_unknown_content_is_a_place_and_never_a_source() {
    let unknown = own(Place::Now, &[]);
    let of_other_stage = of_share(Place::Now, &[]);
    assert_eq!(
        decide(
            LeaseKind::Keep,
            true,
            &[of_other_stage.clone(), unknown.clone()]
        ),
        Decision::Empty(Some((1, Pick::Stage)))
    );
    assert_eq!(
        decide(LeaseKind::Scratch, true, &[of_other_stage, unknown.clone()]),
        Decision::Empty(None)
    );
    let build = of_share(Place::Now, &[(5, When::Files)]);
    for kind in KINDS {
        assert_eq!(
            decide(kind, true, &[unknown.clone(), build.clone()]),
            used(1, 0),
            "{kind:?}"
        );
    }
    assert_eq!(
        decide(LeaseKind::Keep, true, &[own(Place::Soon, &[])]),
        Decision::Wait(0)
    );
}

// [D] A folder that no stage claimed is a place, never a source: the one used longest ago is taken when the share has no
// source, before a new folder is made.
#[test]
fn an_unclaimed_folder_is_a_place_and_never_a_source() {
    let folders = [
        unclaimed(9, &[(0, When::Files)]),
        unclaimed(2, &[(0, When::Files)]),
    ];
    for room in [true, false] {
        assert_eq!(
            decide(LeaseKind::Keep, room, &folders),
            Decision::Empty(Some((1, Pick::Free)))
        );
    }
    assert_eq!(
        decide(LeaseKind::Scratch, true, &folders),
        Decision::Empty(None)
    );
}

fn arb_when() -> impl Strategy<Value = When> {
    prop_oneof![Just(When::Files), Just(When::Stack), Just(When::Soon)]
}

/// A folder in one of the states of the design's table: free and built, free with nothing known in it, held by a job, shared,
/// with closed layers that stack or not, changing or settling; of the job's stage, its share, another share or no stage.
fn arb_folder() -> impl Strategy<Value = Folder> {
    let who = prop_oneof![
        Just((true, false, true)),
        Just((true, false, false)),
        Just((false, false, true)),
        Just((false, false, false)),
        Just((false, true, false)),
    ];
    let state = prop_oneof![
        // free or shared, with its files; a copy may read it, so no job writes in it
        (prop_oneof![Just(Place::Now), Just(Place::Held)], 0usize..6)
            .prop_map(|(p, d)| (p, vec![(d, When::Files)])),
        // free, and nothing known in it; lent; settling or merging with nothing known in it
        prop_oneof![Just(Place::Now), Just(Place::Held), Just(Place::Soon)]
            .prop_map(|p| (p, vec![])),
        // a merge owed: layers that stack, or the newest one that does not
        proptest::collection::vec((0usize..6, arb_when()), 1..4).prop_map(|v| {
            let v = v
                .into_iter()
                .map(|(d, w)| (d, if w == When::Files { When::Stack } else { w }))
                .collect();
            (Place::Soon, v)
        }),
        // merging, pruning or settling, with a known build
        (0usize..6).prop_map(|d| (Place::Soon, vec![(d, When::Soon)])),
    ];
    (who, state, any::<bool>(), 0u64..8).prop_map(
        |((mine, unclaimed, same_share), (place, sources), same_worktree, seq)| Folder {
            mine,
            unclaimed,
            same_share,
            same_worktree,
            seq,
            place,
            sources: sources
                .into_iter()
                .map(|(distance, when)| Source { distance, when })
                .collect(),
        },
    )
}

/// The least distance of the sources of FOLDERS that WANT accepts, of the job's share or stage only.
fn least(folders: &[Folder], want: impl Fn(&Folder, &Source) -> bool) -> Option<usize> {
    folders
        .iter()
        .filter(|f| f.mine || f.same_share)
        .flat_map(|f| f.sources.iter().map(move |s| (f, s)))
        .filter(|(f, s)| want(f, s))
        .map(|(_, s)| s.distance)
        .min()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    // [P] Whatever the folders, with room for one more: a job starts empty only with no source now or soon; the source it
    // uses is the closest one that is now; it waits for a source only when that one is the build of its own tree and no
    // other is here, or when nothing is now; and both kinds name the same source for the same facts.
    #[test]
    fn the_choice_is_warm_and_the_same_for_both_kinds(
        folders in proptest::collection::vec(arb_folder(), 0..8),
    ) {
        let now = least(&folders, |_, s| s.when != When::Soon);
        let soon = least(&folders, |_, s| s.when == When::Soon);
        for kind in KINDS {
            match decide(kind, true, &folders) {
                Decision::Use { folder, source } => {
                    let f = &folders[folder];
                    prop_assert!(f.mine || f.same_share, "{:?}: a stranger's build", kind);
                    prop_assert!(f.sources[source].when != When::Soon);
                    prop_assert_eq!(Some(f.sources[source].distance), now);
                    prop_assert!(soon != Some(0) || now == Some(0), "{:?}: its own tree's build is soon", kind);
                }
                Decision::Wait(i) => {
                    let f = &folders[i];
                    prop_assert!(f.place == Place::Soon);
                    match soon {
                        Some(d) => {
                            prop_assert!(now.is_none() || (d == 0 && now != Some(0)));
                            prop_assert!(f.sources.iter().any(|s| s.when == When::Soon && s.distance == d));
                        }
                        // its own folder with nothing known in it: a place that is soon
                        None => prop_assert!(kind == LeaseKind::Keep && f.mine && now.is_none()),
                    }
                }
                Decision::Empty(at) => {
                    prop_assert_eq!((now, soon), (None, None), "{:?}: empty with a source there", kind);
                    prop_assert!(kind == LeaseKind::Keep || at.is_none(), "a scratch takes no folder");
                    if let Some((i, _)) = at {
                        prop_assert!(folders[i].place == Place::Now);
                        prop_assert!(folders[i].mine || folders[i].unclaimed);
                    }
                }
                Decision::Busy => prop_assert!(false, "{:?}: busy with room for one more", kind),
            }
        }
        let (keep, scratch) = (
            decide(LeaseKind::Keep, true, &folders),
            decide(LeaseKind::Scratch, true, &folders),
        );
        if matches!(scratch, Decision::Use { .. } | Decision::Wait(_)) {
            prop_assert_eq!(keep, scratch);
        }
    }

    // [P] Whatever the folders, with room or with none, for both kinds: a job starts empty only when no folder of its share or
    // stage has a source, now or soon. The rule itself, with no word of a place.
    #[test]
    fn no_job_starts_empty_beside_a_source(
        folders in proptest::collection::vec(arb_folder(), 0..8),
        room in any::<bool>(),
    ) {
        for kind in KINDS {
            if matches!(decide(kind, room, &folders), Decision::Empty(_)) {
                prop_assert_eq!(least(&folders, |_, _| true), None, "{:?}, room {}", kind, room);
            }
        }
    }

    // [P] Whatever the folders, with no room: a scratch chooses as before. A `Keep` job with a folder that holds nothing for it
    // chooses as with room, in that place. With none it uses only a stack or the files of its own folder, waits only for a
    // folder of its own, and never starts empty. It is busy only when no folder takes it, now or soon.
    #[test]
    fn with_no_room_a_keep_job_stays_in_the_folders_it_has(
        folders in proptest::collection::vec(arb_folder(), 0..8),
    ) {
        prop_assert_eq!(
            decide(LeaseKind::Scratch, false, &folders),
            decide(LeaseKind::Scratch, true, &folders)
        );
        let spare = |f: &Folder| f.place == Place::Now && (f.unclaimed || (f.mine && f.sources.is_empty()));
        if folders.iter().any(spare) {
            prop_assert_eq!(
                decide(LeaseKind::Keep, false, &folders),
                decide(LeaseKind::Keep, true, &folders)
            );
            return Ok(());
        }
        let usable = |f: &Folder, s: &Source| match s.when {
            When::Stack => true,
            When::Files => f.mine && f.place == Place::Now,
            When::Soon => false,
        };
        match decide(LeaseKind::Keep, false, &folders) {
            Decision::Use { folder, source } => {
                let (f, s) = (&folders[folder], folders[folder].sources[source]);
                prop_assert!(usable(f, &s));
                prop_assert_eq!(Some(s.distance), least(&folders, usable));
            }
            Decision::Wait(i) => prop_assert!(folders[i].mine && folders[i].place == Place::Soon),
            Decision::Empty(at) => prop_assert!(false, "empty in {:?} with no such folder", at),
            Decision::Busy => {
                prop_assert_eq!(least(&folders, usable), None);
                prop_assert!(!folders.iter().any(|f| f.mine && f.place != Place::Held));
            }
        }
    }
}
