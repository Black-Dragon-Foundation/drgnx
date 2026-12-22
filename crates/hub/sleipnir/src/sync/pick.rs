//! The pool's choice of a folder, as one pure function (docs/develop/sleipnir.md, "The output pool").
//!
//! `Pool::select` reads the facts of the folders no job holds ([`Folder`]) and asks [`decide`]: which folder the job takes,
//! which folder a new one copies, or that the job waits. The rules:
//!
//! - A job of a stage takes the folder of its own stage whose source is closest to its tree, unless a folder of the same
//!   `outputs-share` is strictly closer (the stage that just built this tree, as `build` before `nextest`): then it starts
//!   a new folder as a copy of that one, so it compiles only what its own stage adds.
//! - A copy is a read: any folder that no job holds is a seed, and several new folders may copy it at once. Only a job
//!   that writes needs a folder no copy reads either ([`Folder::takeable`]; every folder in the list is one no job holds).
//! - A new folder copies the closest folder of its share (a job of no stage: of its worktree), else it starts empty. A
//!   folder of another share holds output that the job never reads (the proof run: `clippy` copied 22.5 GB of a build).
//! - A folder of the share that merges, waits for its merge or owes its walk ([`Closed`]) counts with the distance of each
//!   good closed layer of it. When it is strictly closer than each folder the job could start from now, the job stacks on that
//!   layer. Where the layer takes no stack, the job waits for the merge (`MergeWaiting`) only when the layer is the build
//!   of its own tree (distance 0), or when it could start from nothing else: a merge can cost more than a small compile.
//!   So a job starts empty, or in an unclaimed folder, only when its share has no folder at all.

use super::outputs::Pick;

/// What `Pool::select` knows of one folder that no job holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Folder {
    /// The job's own stage built in it last.
    pub mine: bool,
    /// No stage built in it.
    pub unclaimed: bool,
    /// A stage with the job's `outputs-share` built in it, the job's own stage included (never true for an empty share).
    pub same_share: bool,
    /// How many files of the job's tree differ from what the folder was built from (`usize::MAX`: unknown).
    pub distance: usize,
    /// The folder last built the job's own worktree.
    pub same_worktree: bool,
    /// When a job last ended in it: a higher number is newer.
    pub seq: u64,
    /// No copy reads it: a job may write in it.
    pub takeable: bool,
}

/// A good closed layer of a folder of the job's share or stage that is not lendable now and is when its merge or its walk
/// ends (or that folder itself, when it only owes its walk).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Closed {
    /// How many files of the job's tree differ from what it was built from (`usize::MAX`: unknown).
    pub distance: usize,
    pub same_worktree: bool,
    /// When a job last ended in it: a higher number is newer.
    pub seq: u64,
    /// A new layer may stack on it: the file system stacks that deep, and no writer waits for the merge.
    pub stacks: bool,
}

/// What a job does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Borrow the folder at this index of the list, by this rule.
    Take(usize, Pick),
    /// Stack a layer on the closed layer at this index of the closed list.
    Stack(usize),
    /// Wait for the merge or the walk of the folder at this index of the closed list.
    Wait(usize),
    /// Make a new folder; copy the folder at this index (none: it starts empty).
    Copy(Option<usize>),
    /// Every folder the job could take is held and no new one may be made.
    Busy,
}

/// The index of the folder of FOLDERS that WANT accepts and whose source is closest to the job's: then the folder of the
/// job's worktree, then the newest.
fn closest(folders: &[Folder], want: impl Fn(&Folder) -> bool) -> Option<usize> {
    folders
        .iter()
        .enumerate()
        .filter(|(_, f)| want(f))
        .min_by_key(|(_, f)| (f.distance, !f.same_worktree, std::cmp::Reverse(f.seq)))
        .map(|(i, _)| i)
}

/// The oldest folder that WANT accepts.
fn oldest(folders: &[Folder], want: impl Fn(&Folder) -> bool) -> Option<usize> {
    folders
        .iter()
        .enumerate()
        .filter(|(_, f)| want(f))
        .min_by_key(|(_, f)| f.seq)
        .map(|(i, _)| i)
}

/// The folder that a scratch lease views: the closest folder of its share that no job holds (a view is a read, so it takes
/// no folder and needs no room); none: the share has no folder, and the view is empty.
pub(crate) fn scratch_seed(folders: &[Folder]) -> Option<usize> {
    closest(folders, |f| f.same_share)
}

/// The choice for a job of a stage (STAGED) or of no stage, over FOLDERS (the folders no job holds); ROOM: a new folder may
/// be made; CLOSED: the folders of the job's share or stage that are not in FOLDERS because their merge or their walk runs
/// or waits.
pub(crate) fn decide(staged: bool, room: bool, closed: &[Closed], folders: &[Folder]) -> Decision {
    if !staged {
        // a job with no stage: the folder of its worktree, else the least recently used, else a new one
        let taken = folders
            .iter()
            .position(|f| f.takeable && f.same_worktree)
            .or_else(|| oldest(folders, |f| f.takeable));
        return match taken {
            Some(i) => Decision::Take(i, Pick::Free),
            None if room => Decision::Copy(closest(folders, |f| f.same_worktree)),
            None => Decision::Busy,
        };
    }
    // what the job could start from now: its own folder, or a copy of a folder of its share; a closed layer that is closer
    // than each of them is stacked on. One that takes no stack is waited for only when it is the build of the job's own
    // tree, or when there is nothing else to start from: an empty folder would build everything again (desktop,
    // 2026-12-21: 700 crates and some 15 GB of writes for each such job)
    let free = closest(folders, |f| {
        (f.takeable && f.mine) || (room && f.same_share)
    });
    let starts = free.is_some() || closed.iter().any(|c| c.stacks);
    let coming = closed
        .iter()
        .enumerate()
        .filter(|(_, c)| c.stacks || c.distance != 0 || !starts)
        .min_by_key(|(_, c)| {
            (
                std::cmp::Reverse(c.seq),
                c.distance,
                !c.stacks,
                !c.same_worktree,
            )
        })
        .filter(|(_, c)| {
            free.is_none_or(|i| (!c.stacks || !folders[i].mine) && c.distance < folders[i].distance)
        });
    if let Some((i, c)) = coming {
        return if c.stacks {
            Decision::Stack(i)
        } else {
            Decision::Wait(i)
        };
    }
    let own = closest(folders, |f| f.takeable && f.mine);
    let fresher = closest(folders, |f| f.same_share);
    if room
        && let Some(s) = fresher
        && own.is_none_or(|o| s != o && folders[s].distance < folders[o].distance)
    {
        return Decision::Copy(Some(s));
    }
    if let Some(o) = own {
        return Decision::Take(o, Pick::Stage);
    }
    if let Some(u) = oldest(folders, |f| f.takeable && f.unclaimed) {
        return Decision::Take(u, Pick::Free);
    }
    if !room {
        return Decision::Busy;
    }
    Decision::Copy(fresher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn folder(mine: bool, same_share: bool, distance: usize) -> Folder {
        Folder {
            mine,
            unclaimed: false,
            same_share,
            distance,
            same_worktree: false,
            seq: 1,
            takeable: true,
        }
    }

    fn closed(distance: usize, stacks: bool) -> Closed {
        Closed {
            distance,
            same_worktree: false,
            seq: 1,
            stacks,
        }
    }

    // [D] (desktop, 2026-12-22: `nextest` took a free folder 281 files away while `build`'s layer of its tree waited for its
    // merge, and compiled everything again) The closest source wins, free or closed: a closed layer that is strictly
    // closer is stacked on; the build of the job's own tree that takes no stack is waited for; an equally close free
    // folder is taken.
    #[test]
    fn the_closest_source_wins_free_or_closed() {
        let free = [folder(true, true, 281)];
        assert_eq!(
            decide(true, true, &[closed(0, true)], &free),
            Decision::Stack(0)
        );
        assert_eq!(
            decide(true, true, &[closed(0, false)], &free),
            Decision::Wait(0)
        );
        assert_eq!(
            decide(true, false, &[closed(0, true)], &free),
            Decision::Stack(0),
            "a stack needs no room"
        );
        assert_eq!(
            decide(true, true, &[closed(281, true)], &free),
            Decision::Take(0, Pick::Stage),
            "no closer: the free folder"
        );
        assert_eq!(
            decide(true, true, &[closed(3, true), closed(1, true)], &free),
            Decision::Stack(1),
            "the closest of the closed ones"
        );
        assert_eq!(
            decide(true, true, &[closed(usize::MAX, true)], &[]),
            Decision::Stack(0),
            "a share with nothing free: its closed layer, whatever its source"
        );
    }

    // [D] (the manager, 2026-12-22: a merge can cost more than a small compile) A closed layer that takes no stack is waited
    // for only when it is the build of the job's own tree; else the closest folder to start from wins.
    #[test]
    fn a_job_waits_for_a_merge_only_for_the_build_of_its_own_tree() {
        let free = [folder(true, true, 3)];
        assert_eq!(
            decide(true, true, &[closed(2, false)], &free),
            Decision::Take(0, Pick::Stage),
            "closer by one file, and no stack: the free folder"
        );
        assert_eq!(
            decide(true, true, &[closed(2, true)], &free),
            Decision::Stack(0),
            "with a stack the distance alone decides"
        );
        assert_eq!(
            decide(true, true, &[closed(1, false), closed(2, true)], &[]),
            Decision::Stack(1),
            "a stack now, before a wait for a closer layer of another tree"
        );
        assert_eq!(
            decide(true, true, &[closed(0, false), closed(2, true)], &free),
            Decision::Wait(0)
        );
    }

    // [D] the stage's own old folder does not win over the folder that built this tree for the same share
    #[test]
    fn a_closer_folder_of_the_share_is_copied_before_the_stages_own_old_one() {
        let own = folder(true, false, 40);
        let build = folder(false, true, 0);
        assert_eq!(
            decide(true, true, &[], &[own, build]),
            Decision::Copy(Some(1))
        );
    }

    // [D] with no room the stage's own folder is taken, whatever is fresher
    #[test]
    fn a_stage_with_no_room_takes_its_own_folder() {
        let own = folder(true, false, 40);
        let build = folder(false, true, 0);
        assert_eq!(
            decide(true, false, &[], &[own, build]),
            Decision::Take(0, Pick::Stage)
        );
    }

    // [D] an own folder as close as the other one is kept: no copy for nothing
    #[test]
    fn an_equally_close_own_folder_is_taken() {
        let own = folder(true, false, 0);
        let build = folder(false, true, 0);
        assert_eq!(
            decide(true, true, &[], &[own, build]),
            Decision::Take(0, Pick::Stage)
        );
    }

    // [D] a folder that a copy reads is a seed again, and no job takes it
    #[test]
    fn a_folder_that_a_copy_reads_is_a_seed_and_never_taken() {
        let mut build = folder(false, true, 0);
        build.takeable = false;
        assert_eq!(
            decide(true, true, &[], &[build.clone()]),
            Decision::Copy(Some(0))
        );
        let mut own = folder(true, false, 0);
        own.takeable = false;
        assert_eq!(decide(true, false, &[], &[own]), Decision::Busy);
    }

    // [D] (cache design P4: `clippy` seeded from a compiled folder, 22.5 GB of build output it never reads) A new folder of a
    // stage copies a folder of its own share only; with none it starts empty.
    #[test]
    fn a_stage_never_copies_a_folder_of_another_share() {
        let other = folder(false, false, 0);
        assert_eq!(
            decide(true, true, &[], std::slice::from_ref(&other)),
            Decision::Copy(None)
        );
        let same = folder(false, true, 3);
        assert_eq!(
            decide(true, true, &[], &[other, same]),
            Decision::Copy(Some(1))
        );
    }

    // [D] (desktop, 2026-12-21: two `nextest` jobs built 700 crates cold, some 15 GB of writes each, while the only folders
    // of their share settled and merged) A job of a stage whose share has a folder that settles or merges waits for it: it
    // starts no empty folder and takes no unclaimed one. It still copies a free folder of the share, and with no folder of
    // the share coming it starts empty as before.
    #[test]
    fn a_job_waits_for_its_shares_folder_that_settles_or_merges_and_never_starts_cold() {
        let other = folder(false, false, 0);
        let coming = [closed(7, false)];
        assert_eq!(
            decide(true, true, &coming, std::slice::from_ref(&other)),
            Decision::Wait(0)
        );
        let mut unclaimed = folder(false, false, 0);
        unclaimed.unclaimed = true;
        assert_eq!(
            decide(true, true, &coming, std::slice::from_ref(&unclaimed)),
            Decision::Wait(0),
            "an unclaimed folder holds nothing of the share"
        );
        assert_eq!(
            decide(true, true, &[], std::slice::from_ref(&other)),
            Decision::Copy(None)
        );
        let same = folder(false, true, 3);
        assert_eq!(
            decide(true, true, &coming, &[other, same]),
            Decision::Copy(Some(1))
        );
        let own = folder(true, false, 7);
        assert_eq!(
            decide(true, true, &coming, &[own]),
            Decision::Take(0, Pick::Stage),
            "the stage's own folder is taken"
        );
    }

    // [D] A job of no stage that needs a new folder copies the folder of its own worktree only.
    #[test]
    fn a_job_with_no_stage_copies_only_the_folder_of_its_own_worktree() {
        let mut stranger = folder(false, false, 0);
        stranger.takeable = false;
        assert_eq!(
            decide(false, true, &[], &[stranger.clone()]),
            Decision::Copy(None)
        );
        let mut own = folder(false, false, 5);
        (own.takeable, own.same_worktree) = (false, true);
        assert_eq!(
            decide(false, true, &[], &[stranger, own]),
            Decision::Copy(Some(1))
        );
    }

    fn arb_folder() -> impl Strategy<Value = Folder> {
        (
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            prop_oneof![0usize..6, Just(usize::MAX)],
            any::<bool>(),
            0u64..8,
            any::<bool>(),
        )
            .prop_map(
                |(mine, unclaimed, same_share, distance, same_worktree, seq, takeable)| Folder {
                    mine,
                    unclaimed: unclaimed && !mine,
                    same_share: same_share && !unclaimed,
                    distance,
                    same_worktree,
                    seq,
                    takeable,
                },
            )
    }

    fn arb_closed() -> impl Strategy<Value = Closed> {
        (
            prop_oneof![0usize..6, Just(usize::MAX)],
            any::<bool>(),
            0u64..8,
            any::<bool>(),
        )
            .prop_map(|(distance, same_worktree, seq, stacks)| Closed {
                distance,
                same_worktree,
                seq,
                stacks,
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        // [P] whatever the folders: a job takes only a folder no copy reads; a new folder is made only when there is room;
        // a job that has room never takes its own folder while a folder of the share is strictly closer; and a copy takes
        // the closest folder of the share when it takes one at all. A job of a stage uses a closed layer exactly when one
        // that counts is strictly closer than each free folder the job could start from, and then the closest of those: a
        // layer counts when it takes a stack, when it is the build of the job's own tree, or when nothing else is there to
        // start from. So with one coming the job never starts empty and never takes an unclaimed folder.
        #[test]
        fn the_choice_is_safe_and_fresh(
            staged in any::<bool>(),
            room in any::<bool>(),
            closed in proptest::collection::vec(arb_closed(), 0..4),
            folders in proptest::collection::vec(arb_folder(), 0..8),
        ) {
            let share_free = folders.iter().any(|f| f.same_share);
            // what a job of a stage could start from now: its own folder, or a copy of its share's where there is room
            let nearest_free = folders
                .iter()
                .filter(|f| (f.takeable && f.mine) || (room && f.same_share))
                .map(|f| f.distance)
                .min();
            let alone = nearest_free.is_none() && closed.iter().all(|c| !c.stacks);
            let counts = |c: &&Closed| c.stacks || c.distance == 0 || alone;
            let nearest_closed = closed.iter().filter(counts).map(|c| c.distance).min();
            let closer = staged
                && nearest_closed.is_some_and(|c| nearest_free.is_none_or(|f| c < f));
            let got = decide(staged, room, &closed, &folders);
            prop_assert_eq!(
                closer,
                matches!(got, Decision::Stack(_) | Decision::Wait(_)),
                "closed at {:?}, free at {:?}: {:?}", nearest_closed, nearest_free, got
            );
            match got {
                Decision::Stack(i) | Decision::Wait(i) => {
                    prop_assert_eq!(Some(closed[i].distance), nearest_closed);
                    prop_assert_eq!(
                        matches!(got, Decision::Stack(_)),
                        closed.iter().any(|c| Some(c.distance) == nearest_closed && c.stacks),
                        "a stack where one of the closest layers takes it"
                    );
                }
                Decision::Take(i, _) => {
                    prop_assert!(folders[i].takeable);
                    if staged && room {
                        let best = folders
                            .iter()
                            .filter(|f| f.same_share && !f.mine)
                            .map(|f| f.distance)
                            .min();
                        if let Some(d) = best {
                            prop_assert!(
                                folders[i].distance <= d || !folders[i].mine,
                                "an own folder at {} while the share has one at {d}",
                                folders[i].distance
                            );
                        }
                    }
                }
                Decision::Copy(seed) => {
                    prop_assert!(room, "a new folder with no room");
                    prop_assert!(
                        !staged || seed.is_some() || !share_free,
                        "an empty folder while the share has a free one"
                    );
                    // a seed is a folder of the share (a job of a stage) or of the worktree (a job of no stage)
                    if let Some(i) = seed {
                        let ok = if staged { folders[i].same_share } else { folders[i].same_worktree };
                        prop_assert!(ok);
                    }
                    if staged
                        && let Some(d) = folders
                            .iter()
                            .filter(|f| f.same_share)
                            .map(|f| f.distance)
                            .min()
                    {
                        let s = seed.expect("a folder of the share exists: it is the seed");
                        prop_assert!(folders[s].same_share && folders[s].distance == d);
                    }
                }
                Decision::Busy => {
                    prop_assert!(!room, "a job waits while a new folder may be made");
                    prop_assert!(
                        folders.iter().all(|f| !f.takeable || (staged && !f.mine && !f.unclaimed)),
                        "a job waits while a folder it may take is free"
                    );
                }
            }
        }
    }
}
