//! test-pattern: property (P) over the pure record and the hub's rules together: random checks, builds and tests on one
//! runner, with a link that is lost, restarts, power cuts, a full disk, evictions and flat folders. The model plays the
//! hub's job graph and the runner's disk; the results change by the one `transition`, and nothing sleeps.
//!
//! After each step: the tests of a check read their own build and nothing else, a needed result went only for a reason that
//! may meet a need, the folders that a job reads stay as they were, and an event of one result changed no other one. With
//! no more faults every check ends.

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use super::*;
use crate::needs::{Next, Past, after_loss, built_whole, needed};

/// How often a lost build runs again.
const AGAIN: u32 = 2;
/// How many results the disk holds: a new build starts only when there is room.
const ROOM: usize = 4;
/// A result with this many parts gets a flat folder.
const STACK: usize = 3;
const TESTS: usize = 2;

/// What a folder on the disk holds: the files of one job's tree, or (torn) nothing that can be trusted.
#[derive(Clone, Debug, PartialEq)]
struct Files {
    of: String,
    torn: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum JobState {
    Queued,
    Runs,
    Passed,
    Red,
    Lost(Gone),
}

/// A build in the hub's store; the store has them in the order in which they were submitted.
#[derive(Clone, Debug)]
struct Build {
    name: Name,
    partition: &'static str,
    tree: usize,
    state: JobState,
}

#[derive(Clone, Debug, PartialEq)]
enum Test {
    Waits,
    /// It reads the parts of this result, which held these files at its start. The check may wait for another build by now.
    Runs(Name, Vec<(Part, Files)>),
    Ended,
}

#[derive(Clone, Debug, PartialEq)]
enum End {
    Done,
    Red,
    Infra(String),
    Stopped,
}

#[derive(Clone, Debug)]
struct Check {
    partition: &'static str,
    tree: usize,
    build: Name,
    /// The runner said that the result is there, or the build is a job of this check.
    sure: bool,
    lost: Vec<Gone>,
    tests: Vec<Test>,
    end: Option<End>,
}

impl Check {
    /// The check ends: its tests that wait never start. One that runs goes on, and needs its result until it ends.
    fn ends(&mut self, how: End) {
        self.end = Some(how);
        for t in &mut self.tests {
            if *t == Test::Waits {
                *t = Test::Ended;
            }
        }
    }
}

/// A flat folder that is being made: of this result, from these parts.
struct Flat {
    name: Name,
    from: Vec<Part>,
    to: Part,
}

#[derive(Default)]
struct World {
    results: Results,
    disk: BTreeMap<Part, Files>,
    /// The parts whose files a sync wrote.
    synced: BTreeSet<Part>,
    /// The builds with a process on the machine.
    live: BTreeSet<Name>,
    flat: Option<Flat>,
    builds: Vec<Build>,
    checks: Vec<Check>,
    linked: bool,
    boots: u32,
    ids: u32,
}

#[derive(Clone, Debug)]
enum Op {
    /// A check on this tree; an odd tree is the even one with changes that are not committed.
    Submit(usize, bool),
    Offer(u8),
    /// The build ends: 0 cancelled, 1 red, else a pass.
    BuildEnds(u8, u8),
    TestStarts(u8),
    TestEnds(u8),
    Stop(u8),
    Link(bool),
    /// `serve` starts again; the builds whose bit is set live on.
    Serve(u8),
    PowerCut,
    Sync,
    Evict(u8),
    FlatBegins,
    FlatEnds,
    Unreadable(u8),
    ByUser(u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        5 => (0usize..6, any::<bool>()).prop_map(|(t, g)| Op::Submit(t, g)),
        6 => any::<u8>().prop_map(Op::Offer),
        6 => (any::<u8>(), 0u8..8).prop_map(|(i, e)| Op::BuildEnds(i, e)),
        6 => any::<u8>().prop_map(Op::TestStarts),
        5 => any::<u8>().prop_map(Op::TestEnds),
        1 => any::<u8>().prop_map(Op::Stop),
        2 => any::<bool>().prop_map(Op::Link),
        1 => any::<u8>().prop_map(Op::Serve),
        1 => Just(Op::PowerCut),
        3 => Just(Op::Sync),
        3 => any::<u8>().prop_map(Op::Evict),
        2 => Just(Op::FlatBegins),
        2 => Just(Op::FlatEnds),
        1 => any::<u8>().prop_map(Op::Unreadable),
        1 => any::<u8>().prop_map(Op::ByUser),
    ]
}

/// The whole input key of TREE.
fn key(tree: usize) -> String {
    format!("tree-{tree}")
}

fn place(partition: &str) -> Place {
    Place {
        partition: partition.into(),
        share: "objects".into(),
    }
}

/// The Ith of LIST, by any number.
fn nth<T: Clone>(list: &[T], i: u8) -> Option<T> {
    (!list.is_empty()).then(|| list[usize::from(i) % list.len()].clone())
}

impl World {
    fn new() -> World {
        let mut w = World {
            linked: true,
            ..World::default()
        };
        w.boot(true, &BTreeSet::new());
        w
    }

    fn id(&mut self) -> String {
        self.ids += 1;
        format!("j{}", self.ids)
    }

    /// E on the results: no result but the one it names changes.
    fn event(&mut self, name: &Name, e: &Event) {
        let others = |r: &Results| -> Vec<Record> {
            let other = |x: &&Record| x.name != *name;
            r.records().iter().filter(other).cloned().collect()
        };
        let before = others(&self.results);
        self.results
            .transition(e)
            .unwrap_or_else(|err| panic!("{e:?}: {err}"));
        assert_eq!(
            others(&self.results)
                .into_iter()
                .filter(|r| before.iter().any(|b| b.name == r.name))
                .collect::<Vec<_>>(),
            before,
            "{e:?} changed another result"
        );
    }

    // the hub ------------------------------------------------------------------------------------------------------

    fn build_mut(&mut self, name: &Name) -> &mut Build {
        self.builds
            .iter_mut()
            .find(|b| b.name == *name)
            .expect("the hub knows each build")
    }

    /// A build of TREE for a check: the one in flight, or a new job.
    fn a_build(&mut self, partition: &'static str, tree: usize) -> Name {
        let in_flight = self.builds.iter().find(|b| {
            b.partition == partition
                && b.tree == tree
                && matches!(b.state, JobState::Queued | JobState::Runs)
        });
        if let Some(b) = in_flight {
            return b.name.clone();
        }
        let name = Name::new(&self.id(), "target");
        self.builds.push(Build {
            name: name.clone(),
            partition,
            tree,
            state: JobState::Queued,
        });
        name
    }

    fn submit(&mut self, tree: usize, gate: bool) {
        let partition = if gate { "gate" } else { "author" };
        let keys: Vec<String> = self.builds.iter().map(|b| key(b.tree)).collect();
        let past = self.builds.iter().zip(&keys).enumerate();
        let old = built_whole(
            // the role is in a build's whole key: here a gate and an author have the same keys, so it is asked apart
            past.filter(|(_, (b, _))| b.state == JobState::Passed && b.partition == partition)
                .map(|(at, (b, k))| Past {
                    name: &b.name,
                    key: k,
                    at: at as u64,
                }),
            &key(tree),
        )
        .cloned();
        // a runner that is away cannot say that it holds a result: the build runs
        let old = old.filter(|_| self.linked);
        let sure = old.is_none();
        let build = old.unwrap_or_else(|| self.a_build(partition, tree));
        self.checks.push(Check {
            partition,
            tree,
            build,
            sure,
            lost: vec![],
            tests: vec![Test::Waits; TESTS],
            end: None,
        });
    }

    fn needed(&self) -> BTreeSet<Name> {
        needed(self.checks.iter().flat_map(|c| {
            c.tests.iter().map(|t| match t {
                Test::Runs(name, _) => (name, false),
                Test::Waits => (&c.build, false),
                Test::Ended => (&c.build, true),
            })
        }))
    }

    /// The hub sends the whole set and reads the runner's answers; then each check takes its next step.
    fn talk(&mut self) {
        while self.linked {
            let names = self.needed();
            self.results
                .transition(&Event::Needed {
                    names: names.clone(),
                })
                .unwrap();
            for name in &names {
                let state = self.results.get(name).map(|r| r.state.clone());
                let b = self.build_mut(name);
                b.state = match state {
                    Some(State::Making { .. }) => JobState::Runs,
                    Some(State::Ready { passed: true, .. }) => JobState::Passed,
                    Some(State::Ready { passed: false, .. }) => JobState::Red,
                    Some(State::Gone { why }) => JobState::Lost(why),
                    None if b.state == JobState::Queued => JobState::Queued,
                    None => JobState::Lost(Gone::NoRecord),
                };
            }
            if !self.steps() {
                break;
            }
        }
    }

    /// Each check that goes on reads its build's state. True: the needed set changed, so the hub sends it again.
    fn steps(&mut self) -> bool {
        let mut changed = false;
        for i in 0..self.checks.len() {
            let c = self.checks[i].clone();
            if c.end.is_some() {
                continue;
            }
            match self.build_mut(&c.build).state.clone() {
                JobState::Queued | JobState::Runs => {}
                JobState::Passed => self.checks[i].sure = true,
                JobState::Red => {
                    self.checks[i].ends(End::Red);
                    changed = true;
                }
                JobState::Lost(why) => {
                    if !c.tests.contains(&Test::Waits) {
                        continue;
                    }
                    // a result that the runner never confirmed is no loss of this check: its build runs the first time
                    if c.sure {
                        self.checks[i].lost.push(why);
                        let lost = self.checks[i].lost.clone();
                        if let Next::Infra { why } = after_loss(&lost, AGAIN) {
                            self.checks[i].ends(End::Infra(why));
                            changed = true;
                            continue;
                        }
                    }
                    let next = self.a_build(c.partition, c.tree);
                    let c = &mut self.checks[i];
                    (c.build, c.sure) = (next, true);
                    changed = true;
                }
            }
        }
        changed
    }

    // the runner ---------------------------------------------------------------------------------------------------

    fn reads(&self, p: &Part) -> bool {
        self.checks.iter().flat_map(|c| &c.tests).any(|t| match t {
            Test::Runs(_, parts) => parts.iter().any(|(x, _)| x == p),
            _ => false,
        })
    }

    /// A folder that no record names and nobody reads is removed.
    fn sweep(&mut self) {
        let named: BTreeSet<Part> = self.results.parts().into_iter().cloned().collect();
        let gone: Vec<Part> = self
            .disk
            .keys()
            .filter(|p| !named.contains(p) && !self.reads(p))
            .filter(|p| self.flat.as_ref().is_none_or(|f| f.to != **p))
            .cloned()
            .collect();
        for p in gone {
            self.disk.remove(&p);
            self.synced.remove(&p);
        }
    }

    fn held(&self) -> usize {
        let there = |r: &&Record| !matches!(r.state, State::Gone { .. });
        self.results.records().iter().filter(there).count()
    }

    /// Whether a build has room; results that no job needs go first.
    fn room(&mut self) -> bool {
        while self.held() >= ROOM {
            let Some(name) = self.results.evictable().next().map(|r| r.name.clone()) else {
                return false;
            };
            self.event(&name.clone(), &Event::Evict { name });
        }
        true
    }

    fn offer(&mut self, i: u8) {
        let queued: Vec<Build> = self
            .builds
            .iter()
            .filter(|b| b.state == JobState::Queued)
            .filter(|b| self.results.needed().contains(&b.name))
            .cloned()
            .collect();
        let Some(b) = nth(&queued, i).filter(|_| self.linked) else {
            return;
        };
        if !self.room() {
            return;
        }
        let far = |s: &str| s.parse::<usize>().ok().map(|t| t.abs_diff(b.tree));
        let from = self.results.closest(&place(b.partition), usize::MAX, far);
        let from = from.map(|r| r.name.clone());
        let own = Part(b.name.job.clone());
        self.event(
            &b.name,
            &Event::Begin {
                name: b.name.clone(),
                place: place(b.partition),
                key: key(b.tree),
                own: own.clone(),
                from,
            },
        );
        let files = Files {
            of: key(b.tree),
            torn: false,
        };
        self.disk.insert(own, files);
        self.live.insert(b.name);
    }

    fn build_ends(&mut self, i: u8, how: u8) {
        let live: Vec<Name> = self.live.iter().cloned().collect();
        let Some(name) = nth(&live, i) else {
            return;
        };
        self.live.remove(&name);
        let e = match how {
            0 => Event::Cut { name: name.clone() },
            _ => Event::End {
                name: name.clone(),
                source: self.build_mut(&name).tree.to_string(),
                passed: how != 1,
            },
        };
        self.event(&name, &e);
    }

    /// The tests that stand so, also of a check that ended: check and place in it.
    fn tests(&self, is: impl Fn(&Test) -> bool) -> Vec<(usize, usize)> {
        let all = self.checks.iter().enumerate();
        all.flat_map(|(i, c)| c.tests.iter().enumerate().map(move |(j, t)| (i, j, t)))
            .filter(|(.., t)| is(t))
            .map(|(i, j, _)| (i, j))
            .collect()
    }

    fn test_starts(&mut self, i: u8) {
        let ready: Vec<(usize, usize)> = self
            .tests(|t| *t == Test::Waits)
            .into_iter()
            .filter(|(c, _)| {
                let name = &self.checks[*c].build;
                let passed = |b: &Build| b.name == *name && b.state == JobState::Passed;
                self.checks[*c].sure && self.builds.iter().any(passed)
            })
            .collect();
        let Some((c, t)) = nth(&ready, i).filter(|_| self.linked) else {
            return;
        };
        let check = &self.checks[c];
        let tree = key(check.tree);
        let reader = Reader {
            partition: check.partition,
            key: &tree,
        };
        let parts = match self.results.mount(&check.build, reader) {
            Ok(parts) => parts.to_vec(),
            // lost since the last answer: the hub hears of it at the next one
            Err(Refused::Gone(_)) => return,
            Err(e) => panic!("the hub named a wrong result: {e:?}"),
        };
        let seen: Vec<(Part, Files)> = parts
            .into_iter()
            .map(|p| {
                let files = self.disk.get(&p).cloned();
                let files = files.unwrap_or_else(|| panic!("no folder {p:?}"));
                assert!(!files.torn, "a job reads a file that a power cut tore");
                (p, files)
            })
            .collect();
        assert_eq!(seen[0].1.of, tree, "the tests read another tree's build");
        let name = self.checks[c].build.clone();
        self.checks[c].tests[t] = Test::Runs(name, seen);
    }

    fn test_ends(&mut self, i: u8) {
        let runs = self.tests(|t| matches!(t, Test::Runs(..)));
        let Some((c, t)) = nth(&runs, i) else {
            return;
        };
        self.checks[c].tests[t] = Test::Ended;
        let c = &mut self.checks[c];
        if c.end.is_none() && c.tests.iter().all(|t| *t == Test::Ended) {
            c.end = Some(End::Done);
        }
    }

    fn stop(&mut self, i: u8) {
        let open: Vec<usize> = (0..self.checks.len())
            .filter(|c| self.checks[*c].end.is_none())
            .collect();
        if let Some(c) = nth(&open, i) {
            // a stop ends the jobs that run too
            self.checks[c].tests = vec![Test::Ended; TESTS];
            self.checks[c].ends(End::Stopped);
        }
    }

    /// The runner starts; NEW: the machine did too. The second start in a row changes nothing.
    fn boot(&mut self, new: bool, live: &BTreeSet<Name>) {
        self.boots += u32::from(new);
        self.flat = None;
        let e = Event::Restart {
            live: live.clone(),
            boot: format!("boot-{}", self.boots),
        };
        self.results.transition(&e).unwrap();
        let once = self.results.clone();
        self.results.transition(&e).unwrap();
        assert_eq!(self.results, once, "a second restart changed the results");
        self.live = live.clone();
    }

    fn power_cut(&mut self) {
        for (p, f) in &mut self.disk {
            f.torn |= !self.synced.contains(p);
        }
        for c in &mut self.checks {
            // a job that the cut ended runs again, except in a check that ended
            let next = if c.end.is_some() {
                Test::Ended
            } else {
                Test::Waits
            };
            for t in &mut c.tests {
                if matches!(t, Test::Runs(..)) {
                    *t = next.clone();
                }
            }
        }
        self.boot(true, &BTreeSet::new());
    }

    fn sync(&mut self) {
        let parts: Vec<Part> = self.results.owed_sync().into_iter().cloned().collect();
        self.synced.extend(parts.iter().cloned());
        self.results.transition(&Event::Synced { parts }).unwrap();
    }

    fn flat_begins(&mut self) {
        let deep = self.results.records().iter().find_map(|r| match &r.state {
            State::Ready { parts, .. }
                if parts.len() >= STACK && parts.iter().all(|p| self.synced.contains(p)) =>
            {
                Some((r.name.clone(), parts.clone()))
            }
            _ => None,
        });
        let Some((name, from)) = deep.filter(|_| self.flat.is_none()) else {
            return;
        };
        let to = Part(format!("flat-{}", self.id()));
        let files = self.disk[&from[0]].clone();
        self.disk.insert(to.clone(), files);
        self.flat = Some(Flat { name, from, to });
    }

    fn flat_ends(&mut self) {
        let Some(Flat { name, from, to }) = self.flat.take() else {
            return;
        };
        let still = self
            .results
            .get(&name)
            .is_some_and(|r| matches!(&r.state, State::Ready { parts, .. } if *parts == from));
        if still {
            self.synced.insert(to.clone());
            let e = Event::Flattened {
                name: name.clone(),
                from,
                flat: to,
            };
            self.event(&name, &e);
        }
    }

    fn lose(&mut self, i: u8, why: Gone) {
        let ready: Vec<Name> = self
            .results
            .records()
            .iter()
            .filter(|r| matches!(r.state, State::Ready { .. }))
            .map(|r| r.name.clone())
            .collect();
        if let Some(name) = nth(&ready, i) {
            self.event(&name.clone(), &Event::Lost { name, why });
        }
    }

    // the steps ----------------------------------------------------------------------------------------------------

    fn apply(&mut self, op: &Op) {
        match op {
            Op::Submit(tree, gate) => self.submit(*tree, *gate),
            Op::Offer(i) => self.offer(*i),
            Op::BuildEnds(i, how) => self.build_ends(*i, *how),
            Op::TestStarts(i) => self.test_starts(*i),
            Op::TestEnds(i) => self.test_ends(*i),
            Op::Stop(i) => self.stop(*i),
            Op::Link(up) => self.linked = *up,
            Op::Serve(bits) => {
                let lives = |i: usize| bits & (1 << (i % 8)) != 0;
                let live = self.live.iter().enumerate();
                let live = live.filter(|(i, _)| lives(*i)).map(|(_, n)| n.clone());
                self.boot(false, &live.collect());
            }
            Op::PowerCut => self.power_cut(),
            Op::Sync => self.sync(),
            Op::Evict(i) => {
                let free: Vec<Name> = self.results.evictable().map(|r| r.name.clone()).collect();
                if let Some(name) = nth(&free, *i) {
                    self.event(&name.clone(), &Event::Evict { name });
                }
            }
            Op::FlatBegins => self.flat_begins(),
            Op::FlatEnds => self.flat_ends(),
            Op::Unreadable(i) => self.lose(*i, Gone::Unreadable),
            Op::ByUser(i) => self.lose(*i, Gone::ByUser),
        }
        self.talk();
        self.sweep();
        self.check();
    }

    fn check(&self) {
        for r in self.results.records() {
            if let State::Gone { why } = r.state {
                assert!(
                    why.may_meet_a_need() || !self.results.needed().contains(&r.name),
                    "{} is needed and went: {why:?}",
                    r.name
                );
            }
        }
        for p in self.results.parts() {
            assert!(self.disk.contains_key(p), "{p:?} is named and not there");
        }
        for c in &self.checks {
            for t in &c.tests {
                let Test::Runs(_, parts) = t else { continue };
                for (p, files) in parts {
                    assert_eq!(self.disk.get(p), Some(files), "a job's files changed");
                }
            }
        }
    }

    /// No more faults: every check ends, and each folder that is left has a record.
    fn settle(&mut self) {
        self.apply(&Op::Link(true));
        for _ in 0..4 * (self.checks.len() + 1) {
            for _ in 0..ROOM {
                self.apply(&Op::Offer(0));
            }
            while !self.live.is_empty() {
                self.apply(&Op::BuildEnds(0, 2));
            }
            while !self.tests(|t| *t == Test::Waits).is_empty() {
                let before = self.tests(|t| *t == Test::Waits).len();
                self.apply(&Op::TestStarts(0));
                if self.tests(|t| *t == Test::Waits).len() == before {
                    break;
                }
            }
            while !self.tests(|t| matches!(t, Test::Runs(..))).is_empty() {
                self.apply(&Op::TestEnds(0));
            }
        }
        self.apply(&Op::FlatEnds);
        for c in &self.checks {
            assert!(c.end.is_some(), "a check waits for nothing: {c:?}");
            if let Some(End::Infra(why)) = &c.end {
                assert!(c.lost.len() > AGAIN as usize && !why.is_empty(), "{c:?}");
            }
        }
        assert!(self.results.needed().is_empty(), "a need with no job");
        let named: BTreeSet<&Part> = self.results.parts();
        assert_eq!(self.disk.keys().collect::<BTreeSet<_>>(), named);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// [P] property: see the module's text.
    #[test]
    fn tests_read_their_own_build_through_every_fault(ops in prop::collection::vec(op(), 1..90)) {
        let mut w = World::new();
        for o in &ops {
            w.apply(o);
        }
        w.settle();
    }
}
