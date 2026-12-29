//! test-pattern: sandbox (D): how deep a result gets, in a temp folder with the real register and the real locks
//! ([`Case`]).

use std::collections::BTreeMap;

use super::*;

/// The source files of the line of builds; the build of the tree N makes the output that has the name of its file.
pub(super) const NAMES: [&str; 26] = [
    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s",
    "t", "u", "v", "w", "x", "y", "z",
];

/// The tree of the change N: one file away from the tree before it, and further from every other.
pub(super) fn tree(n: usize) -> Vec<(&'static str, &'static str)> {
    let files = NAMES.iter().enumerate();
    files
        .map(|(i, f)| (*f, if i < n { "new" } else { "old" }))
        .collect()
}

pub(super) fn job(n: usize) -> String {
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
        // the older results kept their parts: a removal that is refused takes nothing from a result
        c.sweep();
        let left = ["b00.1.target", "b01.1.target", "b02.1.target.flat1"];
        assert_eq!(c.folders(), left);
        // no job holds a part now, so the plan may take them
        for n in 0..2 {
            plan(n).unwrap();
        }
        assert_eq!(c.folders(), ["b02.1.target.flat1"]);
    })
    .unwrap();
}

/// The size of one file that a build of the rows below makes, and what the folders and the runner's own files may take.
const FILE: u64 = 1 << 20;
const REST: u64 = FILE / 2;

impl Case<'_> {
    /// The bytes that the runner counts for its parts, each part by its name.
    fn counted(&self) -> Vec<(String, u64)> {
        let mut reg = self.reg();
        for _ in 0..3 {
            reg.measure(self.b, std::time::Duration::from_secs(60));
        }
        let items = reg.items();
        assert!(items.iter().all(|i| i.sizing.settled()), "{items:?}");
        items
            .into_iter()
            .filter_map(|i| part_of(&i.id).map(|p| (p.0, i.bytes + i.shared)))
            .collect()
    }

    /// How many files of [`FILE`] bytes the runner counts in all.
    fn files_counted(&self) -> u64 {
        let all = self.counted();
        let sum: u64 = all.iter().map(|(_, n)| n).sum();
        assert!(sum % FILE < REST, "{all:?}");
        sum / FILE
    }

    fn take(&self, part: &str) {
        let id = item_id(part);
        crate::sync::guard::remove_one(self.b, &mut self.reg(), &id, &evict(&id), &|_| Ok(()))
            .unwrap_or_else(|e| panic!("{part}: {e}"));
    }
}

// [D] (2026-12-28: a total that counts a file for a flat folder and again for its part is over its limit too early, and the
// plan takes a warm result for it) The runner counts each file once: before a join, after it, with a second flat folder over
// the same parts, and after one of the flat folders went. What the old parts still free is what no flat folder has.
#[test]
fn the_files_of_a_flat_folder_and_its_parts_are_counted_once() {
    saman::entry(|b| {
        let c = Case::with_depth(b, stacking(64), 3);
        let body = "x".repeat(FILE as usize);
        for (n, files) in [
            (0, vec!["a", "again"]),
            (1, vec!["b"]),
            (2, vec!["c", "again"]),
        ] {
            let files: Vec<(&str, &str)> = files.iter().map(|f| (*f, body.as_str())).collect();
            c.built(&job(n), &tree(n), &files);
        }
        assert_eq!(c.files_counted(), 5);
        c.synced();
        assert!(
            c.join(3, &BTreeSet::new())
                .is_some_and(|t| t.flat.is_some())
        );
        assert_eq!(c.files_counted(), 5, "after the join: {:?}", c.counted());
        let old: BTreeMap<String, u64> = c.counted().into_iter().collect();
        assert_eq!(
            old["b00.1.target"] / FILE,
            1,
            "the file that the third build wrote again"
        );
        assert_eq!(old["b01.1.target"] / FILE, 0);
        assert_eq!(old["b02.1.target.flat1"] / FILE, 4);
        // another build of the same line: its flat folder has files of the same two parts
        let mut other = tree(1);
        other[25].1 = "other";
        c.built("other", &other, &[("d", body.as_str())]);
        assert_eq!(
            c.parts("other").len(),
            3,
            "it started from the second build"
        );
        c.synced();
        assert!(
            c.join(3, &BTreeSet::new())
                .is_some_and(|t| t.flat.is_some())
        );
        assert_eq!(c.files_counted(), 6, "two flat folders: {:?}", c.counted());
        // the second one goes: the files that it counted for the others count there
        c.take("other.1.target.flat1");
        c.sweep();
        assert_eq!(c.files_counted(), 5, "one is gone: {:?}", c.counted());
    })
    .unwrap();
}

// [D] The sizes are read beside the joins, on another thread. A size that was read before a join does not go on record after
// it: the part would count the files of the flat folder until its next event.
#[test]
fn a_size_that_was_read_before_a_join_is_not_kept_after_it() {
    saman::entry(|b| {
        let c = Case::with_depth(b, stacking(64), 2);
        let body = "x".repeat(FILE as usize);
        c.built("one", TREE, &[("a", body.as_str())]);
        c.built("two", NEXT, &[("b", body.as_str())]);
        c.synced();
        let mut reg = c.reg();
        let read = reg.read_sizes(b, std::time::Duration::from_secs(60));
        assert!(
            c.join(2, &BTreeSet::new())
                .is_some_and(|t| t.flat.is_some())
        );
        assert_eq!(reg.keep_sizes(b, read).unwrap(), 2, "it read both parts");
        assert_eq!(c.files_counted(), 2, "{:?}", c.counted());
    })
    .unwrap();
}
