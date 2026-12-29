//! test-pattern: pure (D): one row for each rule of the results' record and of the hub's side; the values are the test's.

use std::collections::BTreeSet;

use super::*;
use crate::needs::{Next, Past, after_loss, built_whole, needed};

const BOOT: &str = "boot-1";

fn n(job: &str) -> Name {
    Name::new(job, "target")
}

fn part(p: &str) -> Part {
    Part(p.into())
}

fn place(partition: &str) -> Place {
    Place {
        partition: partition.into(),
        share: "objects".into(),
    }
}

fn reader<'a>(partition: &'a str, key: &'a str) -> Reader<'a> {
    Reader { partition, key }
}

fn begin(job: &str, from: Option<&str>) -> Event {
    Event::Begin {
        name: n(job),
        place: place("author"),
        key: format!("key-{job}"),
        own: part(job),
        from: from.map(n),
    }
}

fn end(job: &str, passed: bool) -> Event {
    Event::End {
        name: n(job),
        source: format!("source-{job}"),
        passed,
    }
}

fn need(jobs: &[&str]) -> Event {
    Event::Needed {
        names: jobs.iter().map(|j| n(j)).collect(),
    }
}

fn restart(live: &[&str], boot: &str) -> Event {
    Event::Restart {
        live: live.iter().map(|j| n(j)).collect(),
        boot: boot.into(),
    }
}

/// The results after EVENTS, on a runner that started one time.
fn after(events: &[Event]) -> Results {
    let mut r = Results::default();
    r.transition(&restart(&[], BOOT)).unwrap();
    for e in events {
        r.transition(e).unwrap_or_else(|err| panic!("{e:?}: {err}"));
    }
    r
}

fn state(r: &Results, job: &str) -> Option<State> {
    r.get(&n(job)).map(|x| x.state.clone())
}

fn gone(why: Gone) -> Option<State> {
    Some(State::Gone { why })
}

#[test]
fn a_build_puts_its_part_on_the_parts_that_it_started_from() {
    let r = after(&[
        begin("a", None),
        end("a", true),
        begin("b", Some("a")),
        end("b", true),
    ]);
    assert_eq!(
        r.mount(&n("b"), reader("author", "key-b")),
        Ok(&[part("b"), part("a")][..])
    );
    assert_eq!(
        r.mount(&n("a"), reader("author", "key-a")),
        Ok(&[part("a")][..]),
        "the result under it is as it was"
    );
}

#[test]
fn a_mount_is_refused_by_name_for_each_reason() {
    let r = after(&[begin("a", None), end("a", false), begin("b", None)]);
    let ask = |job: &str, partition, key| r.mount(&n(job), reader(partition, key));
    assert_eq!(ask("a", "author", "key-a"), Err(Refused::Red));
    assert_eq!(ask("a", "gate", "key-a"), Err(Refused::OtherPartition));
    assert_eq!(ask("a", "author", "key-b"), Err(Refused::WrongTree));
    assert_eq!(ask("b", "author", "key-b"), Err(Refused::NotReady));
    assert_eq!(
        ask("c", "author", "key-c"),
        Err(Refused::Gone(Gone::NoRecord))
    );
}

#[test]
fn a_result_that_a_job_needs_is_not_evicted_and_goes_after_the_need() {
    let mut r = after(&[need(&["a"]), begin("a", None), end("a", true)]);
    let evict = Event::Evict { name: n("a") };
    assert_eq!(r.evictable().count(), 0);
    assert!(r.transition(&evict).is_err(), "a job needs it");
    assert!(matches!(state(&r, "a"), Some(State::Ready { .. })));
    r.transition(&need(&[])).unwrap();
    assert_eq!(r.evictable().count(), 1);
    r.transition(&evict).unwrap();
    assert_eq!(state(&r, "a"), gone(Gone::Evicted));
    assert!(r.parts().is_empty(), "no record names its folder");
}

#[test]
fn a_part_stays_while_another_result_or_a_running_build_has_it() {
    let r = after(&[
        begin("a", None),
        end("a", true),
        begin("b", Some("a")),
        Event::Evict { name: n("a") },
    ]);
    assert_eq!(r.parts(), BTreeSet::from([&part("a"), &part("b")]));
}

#[test]
fn a_job_that_did_not_end_by_itself_leaves_no_result() {
    let r = after(&[need(&["a"]), begin("a", None), Event::Cut { name: n("a") }]);
    assert_eq!(state(&r, "a"), gone(Gone::NotFinished));
    assert!(r.parts().is_empty());
}

#[test]
fn a_restart_keeps_what_is_ready_and_the_builds_that_live() {
    let r = after(&[
        need(&["a", "b", "c"]),
        begin("a", None),
        end("a", true),
        begin("b", None),
        begin("c", None),
        restart(&["c"], BOOT),
    ]);
    assert!(matches!(state(&r, "a"), Some(State::Ready { .. })));
    assert_eq!(state(&r, "b"), gone(Gone::Crashed));
    assert!(matches!(state(&r, "c"), Some(State::Making { .. })));
    assert_eq!(r.needed().len(), 3, "the last set is still known");
}

#[test]
fn after_another_boot_only_results_whose_every_part_is_on_the_disk_stay() {
    let r = after(&[
        need(&["a", "b", "c"]),
        begin("a", None),
        end("a", true),
        Event::Synced {
            parts: vec![part("a")],
        },
        begin("b", Some("a")),
        end("b", true),
        begin("c", Some("a")),
        restart(&["c"], "boot-2"),
    ]);
    assert!(matches!(state(&r, "a"), Some(State::Ready { .. })));
    assert_eq!(state(&r, "b"), gone(Gone::PowerLoss), "its own part is not");
    assert_eq!(
        state(&r, "c"),
        gone(Gone::PowerLoss),
        "no job of that boot lives"
    );
}

#[test]
fn the_parts_that_a_sync_owes_are_those_of_ended_builds() {
    let r = after(&[
        begin("a", None),
        end("a", true),
        Event::Synced {
            parts: vec![part("a")],
        },
        begin("b", Some("a")),
        end("b", true),
        begin("c", None),
    ]);
    assert_eq!(r.owed_sync(), BTreeSet::from([&part("b")]));
    // a sync that names the part of a running build covers nothing of it
    let mut r = r;
    for e in [
        Event::Synced {
            parts: vec![part("b"), part("c")],
        },
        end("c", true),
    ] {
        r.transition(&e).unwrap();
    }
    assert_eq!(r.owed_sync(), BTreeSet::from([&part("c")]));
}

#[test]
fn a_flat_folder_takes_the_place_of_the_parts_of_one_result_only() {
    let flat = |from: &[&str]| Event::Flattened {
        name: n("b"),
        from: from.iter().map(|p| part(p)).collect(),
        flat: part("flat"),
    };
    let mut r = after(&[
        begin("a", None),
        end("a", true),
        begin("b", Some("a")),
        end("b", true),
    ]);
    assert!(r.transition(&flat(&["b", "a"])).is_err(), "not on the disk");
    r.transition(&Event::Synced {
        parts: vec![part("a"), part("b")],
    })
    .unwrap();
    assert!(r.transition(&flat(&["b"])).is_err(), "of other parts");
    r.transition(&flat(&["b", "a"])).unwrap();
    assert_eq!(
        r.mount(&n("b"), reader("author", "key-b")),
        Ok(&[part("flat")][..])
    );
    assert_eq!(
        r.mount(&n("a"), reader("author", "key-a")),
        Ok(&[part("a")][..])
    );
    r.transition(&restart(&[], "boot-2")).unwrap();
    assert!(
        matches!(state(&r, "b"), Some(State::Ready { .. })),
        "the flat folder is on the disk when it is recorded"
    );
}

#[test]
fn a_reason_stays_until_no_job_asks_for_the_result() {
    let mut r = after(&[
        need(&["a"]),
        begin("a", None),
        end("a", true),
        Event::Lost {
            name: n("a"),
            why: Gone::Unreadable,
        },
    ]);
    assert_eq!(state(&r, "a"), gone(Gone::Unreadable));
    r.transition(&need(&["a"])).unwrap();
    assert_eq!(state(&r, "a"), gone(Gone::Unreadable));
    r.transition(&need(&[])).unwrap();
    assert_eq!(state(&r, "a"), None);
}

#[test]
fn an_event_with_no_exit_is_refused_and_changes_nothing() {
    let before = after(&[begin("a", None), end("a", true), begin("b", None)]);
    let lost = |why| Event::Lost { name: n("a"), why };
    for e in [
        begin("a", None),
        begin("c", Some("b")),
        begin("c", Some("none")),
        end("a", true),
        Event::Cut { name: n("a") },
        Event::Evict { name: n("b") },
        lost(Gone::Evicted),
        lost(Gone::PowerLoss),
        Event::Begin {
            name: n("c"),
            place: place("author"),
            key: "k".into(),
            own: part("a"),
            from: None,
        },
        Event::Begin {
            name: n("c"),
            place: place("gate"),
            key: "k".into(),
            own: part("c"),
            from: Some(n("a")),
        },
    ] {
        let mut r = before.clone();
        assert!(r.transition(&e).is_err(), "{e:?}");
        assert_eq!(r, before, "{e:?}");
    }
}

#[test]
fn the_first_stage_takes_the_closest_then_the_flattest_then_the_newest_result() {
    let mut r = after(&[
        begin("far", None),
        end("far", true),
        begin("deep", Some("far")),
        end("deep", true),
        begin("old", None),
        end("old", true),
        begin("new", None),
        end("new", false),
        begin("runs", None),
    ]);
    let far = |s: &str| match s {
        "source-far" => Some(9),
        "source-lost" => None,
        _ => Some(1),
    };
    let pick = |r: &Results| {
        r.closest(&place("author"), Depth::ANY, far)
            .map(|x| x.name.job.clone())
    };
    assert_eq!(
        pick(&r).as_deref(),
        Some("new"),
        "a red build is a start too"
    );
    r.transition(&Event::Evict { name: n("new") }).unwrap();
    assert_eq!(pick(&r).as_deref(), Some("old"));
    r.transition(&Event::Evict { name: n("old") }).unwrap();
    assert_eq!(pick(&r).as_deref(), Some("deep"));
    assert!(r.closest(&place("gate"), Depth::ANY, far).is_none());
    assert!(r.closest(&place("author"), Depth::ANY, |_| None).is_none());
}

/// The results after the chain a, b on a, c on b, all ended.
fn chain() -> Vec<Event> {
    vec![
        begin("a", None),
        end("a", true),
        begin("b", Some("a")),
        end("b", true),
        begin("c", Some("b")),
        end("c", true),
    ]
}

#[test]
fn a_result_with_no_room_for_one_more_part_is_no_start() {
    let r = after(&chain());
    let far = |s: &str| Some(if s == "source-c" { 0 } else { 5 });
    let pick = |mount| {
        r.closest(&place("author"), Depth::of(mount, usize::MAX), far)
            .map(|x| x.name.job.clone())
    };
    assert_eq!(pick(4).as_deref(), Some("c"));
    assert_eq!(pick(3).as_deref(), Some("a"), "the flattest of the two");
    assert_eq!(pick(1), None);
}

// [D] (the user, 2026-12-28: one stack had 29 parts and 143 GB, and no part of it could go) The smaller of the mount's depth
// and the setting binds. A result of that many parts is no start before its flat folder. A deeper one is of a time with a
// larger depth: it is a start while one mount takes it and one part more.
#[test]
fn a_build_starts_below_the_set_depth_or_from_what_a_larger_depth_made() {
    let starts = |mount, set| {
        let d = Depth::of(mount, set);
        [1, 2, 3, 7, 8, 9, 29, 63, 64, 65]
            .into_iter()
            .filter(|parts| d.leaves_room(*parts))
            .collect::<Vec<usize>>()
    };
    assert_eq!(starts(64, 8), [1, 2, 3, 7, 9, 29, 63]);
    assert_eq!(starts(3, 8), [1, 2], "the mount takes three");
    assert_eq!(Depth::of(64, 8).most, 8);
    assert_eq!(Depth::of(4, 8).most, 4);
    assert_eq!(Depth::of(64, 1).most, 2, "one part is flat already");
    assert_eq!(Depth::of(0, 8).most, 2, "nothing stacks here");
}

// a job that the runner tries again keeps its name
#[test]
fn the_next_attempt_of_a_job_makes_the_result_that_the_last_one_did_not() {
    let mut r = after(&[need(&["a"]), begin("a", None), Event::Cut { name: n("a") }]);
    let again = Event::Begin {
        name: n("a"),
        place: place("author"),
        key: "key-a".into(),
        own: part("a-2"),
        from: None,
    };
    r.transition(&again).unwrap();
    r.transition(&end("a", true)).unwrap();
    assert_eq!(
        r.mount(&n("a"), reader("author", "key-a")),
        Ok(&[part("a-2")][..])
    );
    assert_eq!(r.records().len(), 1, "one record for one name");
}

#[test]
fn the_disk_plan_may_take_a_part_that_no_needed_result_and_no_running_build_has() {
    let mut events = chain();
    events.extend([begin("other", None), end("other", true), need(&["b"])]);
    let r = after(&events);
    let users = |p: &str| {
        r.users(&part(p))
            .map(|x| x.name.job.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(users("b"), ["b", "c"]);
    assert_eq!(
        r.spare(),
        BTreeSet::from([&part("c"), &part("other")]),
        "a and b are parts of a needed result"
    );
    let mut events = chain();
    events.push(begin("runs", Some("a")));
    assert_eq!(
        after(&events).spare(),
        BTreeSet::from([&part("b"), &part("c")]),
        "a build runs over a"
    );
}

#[test]
fn a_flat_folder_is_owed_to_a_deep_result_when_all_of_it_is_on_the_disk() {
    let mut r = after(&chain());
    let owed = |r: &Results, most| {
        r.owed_flat(most)
            .iter()
            .map(|x| x.name.job.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(owed(&r, 2), Vec::<String>::new());
    r.transition(&Event::Synced {
        parts: vec![part("a"), part("b")],
    })
    .unwrap();
    assert_eq!(owed(&r, 2), ["b"], "c has a part that is not on the disk");
    assert_eq!(owed(&r, 3), Vec::<String>::new());
}

// A smaller depth, or the first start of a runner that had none: a flat folder of each old result is one folder of links for
// each of them, and all of them go soon.
#[test]
fn of_the_results_that_are_too_deep_only_the_newest_gets_a_flat_folder() {
    let mut events = chain();
    events.extend([
        begin("d", Some("c")),
        end("d", true),
        begin("e", Some("d")),
        end("e", true),
    ]);
    let mut r = after(&events);
    let parts = r.owed_sync().into_iter().cloned().collect();
    r.transition(&Event::Synced { parts }).unwrap();
    let owed = |r: &Results| {
        r.owed_flat(3)
            .iter()
            .map(|x| x.name.job.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(owed(&r), ["e", "c"], "the newest, then the one of three");
    let from = ["e", "d", "c", "b", "a"].map(part).to_vec();
    let flat = Event::Flattened {
        name: n("e"),
        from,
        flat: part("flat"),
    };
    r.transition(&flat).unwrap();
    assert_eq!(owed(&r), ["c"], "d waits for the disk plan");
}

// [D] The old parts and the results on them are the first to go, because their files are in the flat folder. Not a part that
// another build stands on: without it that result is lost. Nor any part after the flat folder itself went.
#[test]
fn a_flat_folder_takes_over_the_parts_that_no_other_result_stands_on() {
    let mut events = chain();
    events.extend([begin("x", Some("b")), end("x", true)]);
    let mut r = after(&events);
    let parts = r.owed_sync().into_iter().cloned().collect();
    r.transition(&Event::Synced { parts }).unwrap();
    let flat = Event::Flattened {
        name: n("c"),
        from: ["c", "b", "a"].map(part).to_vec(),
        flat: part("flat"),
    };
    r.transition(&flat).unwrap();
    assert_eq!(r.taken_over(), BTreeSet::new(), "x stands on b and a");
    r.transition(&Event::Evict { name: n("x") }).unwrap();
    assert_eq!(r.taken_over(), BTreeSet::from([&part("a"), &part("b")]));
    let read = serde_json::to_string(&r).unwrap();
    let mut read: Results = serde_json::from_str(&read).unwrap();
    assert_eq!(read.taken_over().len(), 2, "after a restart too");
    read.transition(&Event::Evict { name: n("c") }).unwrap();
    assert_eq!(read.taken_over(), BTreeSet::new(), "no flat folder now");
}

#[test]
fn a_need_lasts_until_the_last_job_that_names_the_result_ended() {
    let (a, b) = (n("a"), n("b"));
    let set = |jobs: &[(&Name, bool)]| needed(jobs.iter().copied());
    assert_eq!(
        set(&[(&a, true), (&a, false), (&b, true)]),
        BTreeSet::from([a.clone()])
    );
    assert!(set(&[(&a, true), (&a, true)]).is_empty());
}

#[test]
fn a_check_uses_only_a_build_of_its_whole_tree() {
    let (old, new, dirty) = (n("old"), n("new"), n("dirty"));
    let past = |name, key, at| Past { name, key, at };
    let all = [
        past(&new, "tree", 3),
        past(&old, "tree", 1),
        past(&dirty, "tree+changes", 9),
    ];
    assert_eq!(built_whole(all, "tree"), Some(&new));
    assert_eq!(built_whole(all, "other"), None);
}

#[test]
fn a_lost_build_runs_again_two_times_and_then_the_check_ends_with_every_reason() {
    let lost = [Gone::PowerLoss, Gone::Unreadable, Gone::PowerLoss];
    assert_eq!(after_loss(&lost[..1], 2), Next::Again { n: 1 });
    assert_eq!(after_loss(&lost[..2], 2), Next::Again { n: 2 });
    let Next::Infra { why } = after_loss(&lost, 2) else {
        panic!("a third loss ends the check");
    };
    assert!(why.contains(Gone::PowerLoss.text()), "{why}");
    assert!(why.contains(Gone::Unreadable.text()), "{why}");
}
