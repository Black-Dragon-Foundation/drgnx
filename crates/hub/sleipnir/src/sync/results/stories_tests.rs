//! test-pattern: sandbox (D): the results of builds in a temp folder (`saman::entry`), on a file system that is said to
//! stack. Each row is one story of checks that run beside each other, told through [`Told`], which knows builds, their
//! ends, the housekeeping and the start of a check's tests, and nothing of parts. The rule of each story: the tests of a
//! check start from the build of their own tree, or they do not start; and a new build starts from the closest build.

use super::tests::{Case, Tree, stacking};
use super::{Ending, Start, StartError, Want};
use forseti::results::{Gone, Name, Refused};

/// What a job starts from.
#[derive(Debug, PartialEq)]
enum From {
    /// A build; so many files of the job's tree differ from what it was built from.
    Build(usize),
    /// Nothing: the job compiles everything.
    Nothing,
    /// The job does not start: its build is not there.
    Gone(Gone),
}

struct Told<'a>(Case<'a>);

impl<'a> Told<'a> {
    fn new(b: &'a saman::Blocking) -> Told<'a> {
        Told(Case::new(b, stacking(8)))
    }

    fn build(&self, job: &str, tree: &Tree) -> Start {
        self.0.start(job, tree, &Want::Build).unwrap()
    }

    /// The build S of TREE ends well, with some files made.
    fn ends(&self, s: Start, tree: &Tree) {
        for n in ["one", "two", "three", "four"] {
            self.0.write(&s, n, tree[0].1);
        }
        self.0.end(s, Ending::Passed, tree);
    }

    /// The housekeeping that follows a result runs to its end.
    fn housekeeping(&self) {
        self.0.housekeeping(8);
    }

    fn from(start: &Start) -> From {
        match &start.from {
            Some((_, distance)) => From::Build(*distance),
            None => From::Nothing,
        }
    }

    /// The tests of a check on TREE, whose build is the job BUILD, ask for their start.
    fn tests(&self, job: &str, build: &str, tree: &Tree) -> (From, Option<String>) {
        match self.0.over(job, build, tree) {
            Ok(s) => (Self::from(&s), self.0.sees(&s, "one")),
            Err(StartError::Refused {
                why: Refused::Gone(why),
                ..
            }) => (From::Gone(why), None),
            Err(e) => panic!("{e:?}"),
        }
    }
}

const BASE: &Tree = &[("a.rs", "1"), ("b.rs", "1"), ("c.rs", "1"), ("d.rs", "1")];
const FAR: &Tree = &[("a.rs", "9"), ("b.rs", "9"), ("c.rs", "9"), ("d.rs", "1")];
const NEAR: &Tree = &[("a.rs", "2"), ("b.rs", "1"), ("c.rs", "1"), ("d.rs", "1")];

// [D] (check `h-gate-zero-1`, 2026-12-25) Two builds of two trees end short after each other, and the housekeeping runs. The
// tests of each check start from the build of their tree.
#[test]
fn the_tests_of_each_of_two_builds_start_from_their_own_after_the_housekeeping() {
    saman::entry(|b| {
        let t = Told::new(b);
        let base = t.build("base", BASE);
        t.ends(base, BASE);
        t.housekeeping();
        let (ours, other) = (t.build("ours", NEAR), t.build("other", FAR));
        t.ends(ours, NEAR);
        t.ends(other, FAR);
        t.housekeeping();
        assert_eq!(
            t.tests("t1", "ours", NEAR),
            (From::Build(0), Some("2".into()))
        );
        assert_eq!(
            t.tests("t2", "other", FAR),
            (From::Build(0), Some("9".into()))
        );
    })
    .unwrap();
}

// [D] (2026-12-23: 6 of 18 shards) The housekeeping of a build runs while its tests start, one after the other: each of them
// starts from its build, before and after.
#[test]
fn tests_that_meet_the_housekeeping_of_their_build_start_from_it() {
    saman::entry(|b| {
        let t = Told::new(b);
        let base = t.build("base", BASE);
        t.ends(base, BASE);
        let ours = t.build("ours", NEAR);
        t.ends(ours, NEAR);
        let first = t.0.over("t1", "ours", NEAR).unwrap();
        // each step of the housekeeping, with the flat folder at two parts
        t.0.housekeeping(2);
        assert_eq!(
            t.tests("t2", "ours", NEAR),
            (From::Build(0), Some("2".into()))
        );
        assert_eq!(
            t.0.sees(&first, "one").as_deref(),
            Some("2"),
            "the first one still reads what it read at its start"
        );
    })
    .unwrap();
}

// [D] (2026-12-25: about 90 crates again for each branch) A build of a far tree ends, then a build of a tree near the base
// starts: the base is still there, and one file differs.
#[test]
fn a_build_near_the_base_starts_from_it_after_a_build_of_a_far_tree() {
    saman::entry(|b| {
        let t = Told::new(b);
        let base = t.build("base", BASE);
        assert_eq!(Told::from(&base), From::Nothing);
        t.ends(base, BASE);
        t.housekeeping();
        let far = t.build("far", FAR);
        t.ends(far, FAR);
        t.housekeeping();
        let near = t.build("near", NEAR);
        assert_eq!(Told::from(&near), From::Build(1));
        assert_eq!(near.touched, 1, "the tool finds one file changed");
    })
    .unwrap();
}

// [D] (check `h-gate-rows-1`, 2026-12-25) The build of a check is gone, and a build of nearly the same tree is there: its tests
// do not start from that one.
#[test]
fn tests_whose_build_is_gone_do_not_start_from_another_build() {
    saman::entry(|b| {
        let t = Told::new(b);
        let ours = t.build("ours", BASE);
        t.ends(ours, BASE);
        let other = t.build("other", NEAR);
        t.ends(other, NEAR);
        t.0.store.lost(b, &Name::new("ours", "target")).unwrap();
        t.housekeeping();
        assert_eq!(t.tests("t1", "ours", BASE).0, From::Gone(Gone::Unreadable));
        assert_eq!(
            t.tests("t2", "other", NEAR),
            (From::Build(0), Some("2".into())),
            "the build over it is as it was"
        );
    })
    .unwrap();
}
