//! test-pattern: sandbox (D): how deep a result gets, in a temp folder with the real register and the real locks
//! ([`Case`]).

use super::*;

/// The source files of the line of builds; the build of the tree N makes the output that has the name of its file.
const NAMES: [&str; 26] = [
    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s",
    "t", "u", "v", "w", "x", "y", "z",
];

/// The tree of the change N: one file away from the tree before it, and further from every other.
fn tree(n: usize) -> Vec<(&'static str, &'static str)> {
    let files = NAMES.iter().enumerate();
    files
        .map(|(i, f)| (*f, if i < n { "new" } else { "old" }))
        .collect()
}

fn job(n: usize) -> String {
    format!("b{n:02}")
}

// [D] (the user, 2026-12-28: a stack of 29 parts) A line of builds, with the books after each build or only after each fifth:
// no result has more parts than the setting, and each build starts from the last result with room. None starts cold.
#[test]
fn a_long_chain_of_builds_never_has_more_parts_than_the_setting() {
    saman::entry(|b| {
        for every in [1, 5] {
            let c = Case::with_depth(b, stacking(64), 8);
            for (n, made) in NAMES.iter().enumerate() {
                let s = c.start(&job(n), &tree(n), &Want::Build).unwrap();
                let far = s.from.as_ref().map_or(0, |(_, far)| *far);
                assert!(n == 0 || (1..=every).contains(&far), "{n}: {far} files");
                c.write(&s, made, "1");
                assert!(c.end(s, Ending::Passed, &tree(n)));
                let parts = c.parts(&job(n)).len();
                assert!(parts <= 8, "{n}: {parts} parts");
                if n % every == 0 {
                    c.housekeeping(Depth::of(64, 8).most);
                    assert!(c.parts(&job(n)).len() < 8, "{n}: joined at eight");
                }
            }
        }
    })
    .unwrap();
}

// [D] The first start of a runner that had no set depth: its deep stack is a start, so no build is cold. One call joins one
// result, the newest first; the older ones that are too deep are left to the disk plan.
#[test]
fn a_stack_of_a_larger_depth_is_a_start_and_only_the_newest_is_joined() {
    saman::entry(|b| {
        let mut c = Case::with_depth(b, stacking(64), 64);
        for (n, made) in NAMES.iter().enumerate().take(12) {
            c.built(&job(n), &tree(n), &[(*made, "1")]);
        }
        assert_eq!(c.parts(&job(11)).len(), 12);
        c.store = Store::new(c.root.path(), stacking(64), limits(0, 8));
        let s = c.start("next", &tree(12), &Want::Build).unwrap();
        assert_eq!(s.from, Some((name(&job(11)), 1)));
        c.write(&s, NAMES[12], "1");
        assert!(c.end(s, Ending::Passed, &tree(12)));
        c.synced();
        let most = Depth::of(64, 8).most;
        let mut joined: Vec<(String, usize)> = vec![];
        while let Some(t) = c.join(most, &BTreeSet::new()) {
            assert!(t.flat.is_some(), "{t:?}");
            // the result of eight parts is owed one too, in a call of its own
            joined.push((t.name.job, c.parts(&job(7)).len()));
        }
        assert_eq!(joined, [("next".to_string(), 8), (job(7), 1)]);
        assert_eq!(c.parts("next").len(), 1);
        let s = c.over("t", "next", &tree(12)).unwrap();
        for f in &NAMES[..13] {
            assert_eq!(c.sees(&s, f).as_deref(), Some("1"), "{f}");
        }
    })
    .unwrap();
}

// [D] A join that ends with an error in the middle (a full disk gives one too): the result keeps its parts and its files, the
// half folder goes, and the next call takes the next result.
#[test]
fn a_join_that_fails_leaves_the_result_and_the_next_call_takes_another() {
    saman::entry(|b| {
        let mut c = Case::with_depth(b, stacking(64), 2);
        c.built("one", TREE, &[("lib", "1")]);
        c.built("two", NEXT, &[("bin", "2")]);
        // the links are made, and then the rule of the units cannot be read
        c.prune = Some(PruneDecl {
            used: "used-units".into(),
            key: "(".into(),
            dirs: vec!["deps".into()],
        });
        c.built("three", NEXT, &[("used-units", "3")]);
        c.synced();
        let first = c.join(2, &BTreeSet::new()).expect("a result is owed one");
        assert_eq!((first.name, first.flat), (name("three"), None));
        assert_eq!(c.parts("three").len(), 2);
        assert_eq!(c.parts("two").len(), 2, "one in a call");
        let half = "three.1.target.flat1".to_string();
        assert!(c.folders().contains(&half), "the row can fail");
        assert_eq!(c.sweep().gone, 1);
        let left = ["one.1.target", "three.1.target", "two.1.target"];
        assert_eq!(c.folders(), left);
        let s = c.over("t", "three", NEXT).unwrap();
        assert_eq!(c.sees(&s, "lib").as_deref(), Some("1"));
        let tried = BTreeSet::from([name("three")]);
        let next = c.join(2, &tried).expect("the next one");
        assert_eq!(next.name, name("two"));
        assert_eq!(c.parts("two").len(), 1);
        assert_eq!(c.join(2, &tried), None);
    })
    .unwrap();
}

// [D] The parts under a flat folder: the plan may take them, and one that a running job reads stays, whole, until that job
// ended. Then all of them go.
#[test]
fn a_part_that_a_job_reads_stays_until_the_job_ended() {
    saman::entry(|b| {
        let c = Case::with_depth(b, stacking(64), 3);
        for (n, made) in NAMES.iter().enumerate().take(3) {
            c.built(&job(n), &tree(n), &[(*made, "1")]);
        }
        c.need(&[&job(2)]);
        let reads = c.over("t", &job(2), &tree(2)).unwrap();
        assert_eq!(reads.below.len(), 3);
        c.housekeeping(3);
        assert_eq!(c.parts(&job(2)).len(), 1);
        let plan = |n: usize| {
            let id = item_id(&format!("{}.1.target", job(n)));
            crate::sync::guard::remove_one(b, &mut c.reg(), &id, &evict(&id), &|_| Ok(()))
        };
        for n in 0..3 {
            assert!(plan(n).is_err(), "{n}: a job reads it");
        }
        assert_eq!(c.sweep().gone, 0);
        for f in &NAMES[..3] {
            assert_eq!(c.sees(&reads, f).as_deref(), Some("1"), "{f}");
        }
        assert!(!c.end(reads, Ending::Passed, &tree(2)));
        // the plan took the results over these parts; no job holds a part now
        c.sweep();
        assert_eq!(c.folders(), ["b02.1.target.flat1"]);
    })
    .unwrap();
}
