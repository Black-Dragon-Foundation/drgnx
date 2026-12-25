//! test-pattern: pure (D): the stories of checks beside each other that were red on the old pool, and
//! those of a power cut, told on the record alone. The disk is not here:
//! the same stories run on a real pool in the runner's tests.

use std::collections::BTreeSet;

use super::*;
use crate::needs::{Next, Past, after_loss, built_whole};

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
    boots: u32,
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
        let from = self
            .results
            .closest(&Told::place(), usize::MAX, far)
            .cloned();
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

    /// A sync of every part that owes one.
    fn sync(&mut self) {
        let parts = self.results.owed_sync().into_iter().cloned().collect();
        self.event(&Event::Synced { parts });
    }

    /// The flat folder of NAME, which stands on BASE, takes the place of its parts.
    fn flat(&mut self, name: &Name, base: &Name) -> villa::Result<()> {
        self.results.transition(&Event::Flattened {
            name: name.clone(),
            from: [name, base].map(|n| Part(n.job.clone())).into(),
            flat: Part("flat".into()),
        })
    }

    fn power_cut(&mut self) {
        self.boots += 1;
        self.event(&Event::Restart {
            live: BTreeSet::new(),
            boot: format!("boot-{}", self.boots),
        });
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
    t.sync();
    t.flat(&ours, &base).unwrap();
    t.housekeeping();
    assert_eq!(t.tests(&ours, NEAR), Start::From(0));
}

/// The power is cut before the sync of a build: its result is lost whatever its files look like, and the build runs again. The
/// durable build under it stays.
#[test]
fn a_build_that_no_sync_covered_is_lost_in_a_power_cut_and_runs_again() {
    let mut t = Told::default();
    let (base, _) = t.build(BASE);
    t.ends(&base, BASE);
    t.sync();
    let (ours, _) = t.build(NEAR);
    t.need(&[&ours]);
    t.ends(&ours, NEAR);
    assert_eq!(t.tests(&ours, NEAR), Start::From(0), "no test waits for it");
    t.power_cut();
    let Some(State::Gone { why }) = t.results.get(&ours).map(|r| r.state.clone()) else {
        panic!("the files of {ours} may be empty");
    };
    assert_eq!(why, Gone::PowerLoss);
    assert_eq!(after_loss(&[why], 2), Next::Again { n: 1 });
    assert_eq!(t.build(NEAR).1, Start::From(1), "from the durable base");
}

/// The power is cut while a flat folder is made: no record names the half folder, and the result stays on its parts. A flat
/// folder of parts that are not on the disk is refused.
#[test]
fn a_half_flat_folder_is_never_a_result() {
    let mut t = Told::default();
    let (base, _) = t.build(BASE);
    t.ends(&base, BASE);
    let (ours, _) = t.build(NEAR);
    t.need(&[&ours]);
    t.ends(&ours, NEAR);
    assert!(t.flat(&ours, &base).is_err(), "its parts are not durable");
    t.sync();
    // the runner makes the folder now; the cut comes before the event that records it
    t.power_cut();
    assert!(!t.results.parts().contains(&Part("flat".into())));
    assert_eq!(t.tests(&ours, NEAR), Start::From(0), "from its parts");
    // made whole, it is recorded, and the next cut leaves it
    t.flat(&ours, &base).unwrap();
    assert!(t.results.parts().contains(&Part("flat".into())));
    t.power_cut();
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
