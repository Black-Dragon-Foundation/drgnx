//! test-pattern: pure (D): the four stories that were red on the old pool, told on the record alone. The disk is not here:
//! the same stories run on a real pool in the runner's tests.

use super::*;
use crate::needs::{Past, built_whole};

/// A tree: its name (the whole input key) and how far it is from the base.
type Tree = (&'static str, usize);

const BASE: Tree = ("base", 0);
const NEAR: Tree = ("near", 1);
const FAR: Tree = ("far", 90);

#[derive(Debug, PartialEq)]
enum Start {
    /// A result of a tree so many files away.
    From(usize),
    Empty,
    NotYet,
}

#[derive(Default)]
struct Told {
    results: Results,
    jobs: u32,
}

impl Told {
    fn event(&mut self, e: &Event) {
        self.results
            .transition(e)
            .unwrap_or_else(|err| panic!("{e:?}: {err}"));
    }

    fn place() -> Place {
        Place {
            partition: "author".into(),
            share: "objects".into(),
        }
    }

    /// A build of TREE starts, from the closest result; its name and its start.
    fn build(&mut self, tree: Tree) -> (Name, Start) {
        self.jobs += 1;
        let name = Name::new(&format!("j{}", self.jobs), "target");
        let far = |s: &str| s.parse::<usize>().ok().map(|at| at.abs_diff(tree.1));
        let from = self.results.closest(&Told::place(), far).cloned();
        let start = match from.as_ref().map(|r| &r.state) {
            Some(State::Ready { source, .. }) => Start::From(far(source).unwrap()),
            _ => Start::Empty,
        };
        self.event(&Event::Begin {
            name: name.clone(),
            place: Told::place(),
            key: tree.0.into(),
            own: Part(name.job.clone()),
            from: from.map(|r| r.name),
        });
        (name, start)
    }

    fn ends(&mut self, name: &Name, tree: Tree) {
        self.event(&Event::End {
            name: name.clone(),
            source: tree.1.to_string(),
            passed: true,
        });
    }

    /// The disk plan takes everything that it may take.
    fn housekeeping(&mut self) {
        let names: Vec<Name> = self.results.evictable().map(|r| r.name.clone()).collect();
        for name in names {
            self.event(&Event::Evict { name });
        }
    }

    fn need(&mut self, names: &[&Name]) {
        let names = names.iter().map(|n| (*n).clone()).collect();
        self.event(&Event::Needed { names });
    }

    /// The tests of a check on TREE, whose build is NAME, ask for their start.
    fn tests(&self, name: &Name, tree: Tree) -> Start {
        let reader = Reader {
            partition: "author",
            key: tree.0,
        };
        match self.results.mount(name, reader) {
            Ok(_) => Start::From(0),
            Err(_) => Start::NotYet,
        }
    }
}

/// The check `h-gate-zero-1`: two builds of two trees end short after each other, and the housekeeping runs.
#[test]
fn the_tests_of_the_first_of_two_builds_start_from_it_after_the_housekeeping() {
    let mut t = Told::default();
    let (ours, _) = t.build(NEAR);
    let (other, _) = t.build(FAR);
    t.need(&[&ours, &other]);
    t.ends(&ours, NEAR);
    t.ends(&other, FAR);
    t.housekeeping();
    assert_eq!(t.tests(&ours, NEAR), Start::From(0));
    assert_eq!(t.tests(&other, FAR), Start::From(0));
}

/// The tests are admitted, then the housekeeping of their build runs, then they ask for their start.
#[test]
fn tests_that_meet_the_housekeeping_of_their_build_start_from_it() {
    let mut t = Told::default();
    let (base, _) = t.build(BASE);
    t.ends(&base, BASE);
    let (ours, _) = t.build(NEAR);
    t.need(&[&ours]);
    assert_eq!(t.tests(&ours, NEAR), Start::NotYet, "its build runs");
    t.ends(&ours, NEAR);
    let parts: Vec<Part> = [&ours.job, &base.job].map(|j| Part(j.clone())).into();
    t.event(&Event::Flattened {
        name: ours.clone(),
        from: parts,
        flat: Part("flat".into()),
    });
    t.housekeeping();
    assert_eq!(t.tests(&ours, NEAR), Start::From(0));
}

/// A build of a far tree ends, then a build of a tree near the base starts.
#[test]
fn a_build_near_the_base_starts_from_it_after_a_build_of_a_far_tree() {
    let mut t = Told::default();
    let (base, first) = t.build(BASE);
    assert_eq!(first, Start::Empty);
    t.ends(&base, BASE);
    let (far, _) = t.build(FAR);
    t.ends(&far, FAR);
    assert_eq!(t.build(NEAR).1, Start::From(1));
}

/// The check `h-gate-rows-1`: a tree is built, then the same commit with changed files, which ends last. A check with only
/// tests on the first tree gets that tree's build; when that result is gone, no other one stands for it.
#[test]
fn a_reused_build_is_the_one_of_the_whole_tree_or_the_build_runs() {
    let mut t = Told::default();
    let (clean, _) = t.build(("commit", 0));
    t.ends(&clean, ("commit", 0));
    let (changed, _) = t.build(("commit+changes", 1));
    t.ends(&changed, ("commit+changes", 1));
    let past = |name, key, at| Past {
        name,
        partition: "author",
        key,
        at,
    };
    let all = [
        past(&clean, "commit", 1),
        past(&changed, "commit+changes", 2),
    ];
    let name = built_whole(all, "author", "commit").expect("the tree was built");
    assert_eq!(name, &clean);
    t.need(&[name]);
    t.housekeeping();
    assert_eq!(t.tests(name, ("commit", 0)), Start::From(0));
    t.event(&Event::Lost {
        name: clean.clone(),
        why: Gone::ByUser,
    });
    let reader = Reader {
        partition: "author",
        key: "commit",
    };
    assert_eq!(
        t.results.mount(name, reader),
        Err(Refused::Gone(Gone::ByUser)),
        "the build runs again"
    );
    assert_eq!(t.results.mount(&changed, reader), Err(Refused::WrongTree));
}
