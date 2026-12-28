//! test-pattern: pure (D): one line of many builds on one runner. Each build starts from the closest result, and after each
//! one come the books of a runner: the sync, the flat folder and the disk plan. The files and the clock are the test's.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::disk::plan::{Df, Pass, PlanPins, plan};
use crate::disk::policy::{DiskPolicy, builtin};
use crate::disk::value::Entry;
use crate::disk::{DiskItem, ItemKind};
use crate::model::{JobTrust, MachineRole};

const GB: u64 = 1_000_000_000;
/// The files that one tree makes, a gigabyte each, and how many of them the build of the next tree writes again.
const TREE: u64 = 20;
const CHANGE: u64 = 3;
const HOUR: u64 = 3600;

/// A folder on the disk: its files (the name, and the build that wrote it), when it was made and its last use.
struct Folder {
    files: BTreeMap<u64, u64>,
    made: u64,
    used: u64,
    /// The number of a flat folder: the later one has the higher number.
    flat: Option<u64>,
}

/// A test that waits or runs for a long time over one build.
struct Test {
    build: Name,
    /// The parts that its build had when it came: it reads them until its end, also after a join.
    parts: BTreeSet<Part>,
    /// The last build that it is there for.
    until: u64,
}

struct Line {
    results: Results,
    depth: Depth,
    policy: DiskPolicy,
    now: u64,
    disk: BTreeMap<Part, Folder>,
    flats: u64,
    tests: Vec<Test>,
}

impl Line {
    /// A runner whose owner gives it LIMIT bytes of a disk that is never full: only the limit makes a pass remove.
    fn new(depth: Depth, limit: u64) -> Line {
        let mut policy = builtin(10 * limit, MachineRole::Dedicated);
        policy.quota = Some(limit);
        Line {
            results: Results::default(),
            depth,
            policy,
            now: 1_000_000,
            disk: BTreeMap::new(),
            flats: 0,
            tests: vec![],
        }
    }

    fn place() -> Place {
        Place {
            partition: "author".into(),
            share: "objects".into(),
        }
    }

    fn event(&mut self, e: &Event) {
        self.results
            .transition(e)
            .unwrap_or_else(|err| panic!("{e:?}: {err}"));
    }

    /// The build of the tree N, from its start to its end: how far its start was (none: it started empty).
    fn build(&mut self, n: u64) -> Option<usize> {
        self.now += HOUR;
        let name = Name::new(&format!("b{n:04}"), "target");
        let far = |s: &str| s.parse::<u64>().ok().map(|t| t.abs_diff(n) as usize);
        let from = self
            .results
            .closest(&Line::place(), self.depth, far)
            .cloned();
        let own = Part(name.job.clone());
        self.event(&Event::Begin {
            name: name.clone(),
            place: Line::place(),
            key: n.to_string(),
            own: own.clone(),
            from: from.as_ref().map(|r| r.name.clone()),
        });
        let written = if from.is_some() { CHANGE } else { TREE };
        let folder = Folder {
            files: (0..written).map(|k| ((n * CHANGE + k) % TREE, n)).collect(),
            made: self.now,
            used: self.now,
            flat: None,
        };
        self.disk.insert(own, folder);
        for p in from.iter().flat_map(|r| r.state.parts()) {
            self.disk.get_mut(p).expect("a part of a result").used = self.now;
        }
        // the tests of the last tree still run
        self.keeps_its_limit();
        self.now += HOUR;
        self.event(&Event::End {
            name: name.clone(),
            source: n.to_string(),
            passed: true,
        });
        self.tests.retain(|t| t.until > n);
        let waits = self.tests.iter().map(|t| t.build.clone());
        let names = waits.chain([name]).collect();
        self.event(&Event::Needed { names });
        let parts = self.results.owed_sync().into_iter().cloned().collect();
        self.event(&Event::Synced { parts });
        self.join();
        self.keeps_its_limit();
        from.and_then(|r| match &r.state {
            State::Ready { source, .. } => far(source),
            _ => None,
        })
    }

    /// A test of the build N comes, and is there until the build UNTIL ended.
    fn test(&mut self, n: u64, until: u64) -> usize {
        let build = Name::new(&format!("b{n:04}"), "target");
        let r = self.results.get(&build).expect("the build of the test");
        let parts: BTreeSet<Part> = r.state.parts().cloned().collect();
        let held = parts.len();
        self.tests.push(Test {
            build,
            parts,
            until,
        });
        held
    }

    fn join(&mut self) {
        loop {
            let owed = self.results.owed_flat(self.depth.most);
            let first = owed.first().map(|r| {
                let parts = r.state.parts().cloned().collect::<Vec<_>>();
                (r.name.clone(), parts)
            });
            let Some((name, from)) = first else {
                return;
            };
            let mut files = BTreeMap::new();
            // the top part comes first, and its file hides the ones of the same name under it
            for (file, by) in from.iter().flat_map(|p| &self.disk[p].files) {
                files.entry(*file).or_insert(*by);
            }
            self.flats += 1;
            let flat = Part(format!("{}.flat{}", from[0].0, self.flats));
            let folder = Folder {
                files,
                made: self.now,
                used: self.now,
                flat: Some(self.flats),
            };
            self.disk.insert(flat.clone(), folder);
            self.event(&Event::Flattened { name, from, flat });
        }
    }

    /// The bytes of each folder as the runner counts them: a file that has a name in more than one counts at the last flat one.
    fn sizes(&self) -> BTreeMap<&Part, u64> {
        let mut by_age: Vec<(&Part, &Folder)> = self.disk.iter().collect();
        by_age.sort_by_key(|(_, f)| std::cmp::Reverse(f.flat));
        let mut seen = BTreeSet::new();
        by_age
            .into_iter()
            .map(|(p, f)| {
                let own = f.files.iter().filter(|file| seen.insert(*file)).count();
                (p, own as u64 * GB)
            })
            .collect()
    }

    fn bytes(&self) -> u64 {
        self.sizes().values().sum()
    }

    /// The parts that a job reads.
    fn read(&self) -> BTreeSet<Part> {
        let tests = self.tests.iter();
        tests.flat_map(|t| t.parts.iter().cloned()).collect()
    }

    /// What no record names goes, then what the disk plan takes. Jobs run at every moment: the runner is never idle.
    fn keeps_its_limit(&mut self) {
        self.sweep();
        let spare = self.results.spare();
        let read = self.read();
        let held = |p: &&Part| !spare.contains(*p) || read.contains(*p);
        let ids = |parts: BTreeSet<&Part>| parts.into_iter().map(|p| p.0.clone()).collect();
        let ready = |r: &&Record| matches!(r.state, State::Ready { .. });
        let last = self.results.records().iter().filter(ready).next_back();
        let pins = PlanPins {
            active: ids(self.disk.keys().filter(held).collect()),
            dead: ids(self.results.taken_over()),
            latest: ids(last.into_iter().flat_map(|r| r.state.parts()).collect()),
            ..PlanPins::default()
        };
        let sizes = self.sizes();
        let items: Vec<Entry> = self
            .disk
            .iter()
            .map(|(p, folder)| Entry {
                item: DiskItem {
                    id: p.0.clone(),
                    kind: ItemKind::Output,
                    owner: "p".into(),
                    machine: String::new(),
                    bytes: sizes[p],
                    last_used: folder.used,
                    created: folder.made,
                    name: None,
                    budget_bytes: None,
                    shared: 0,
                    family: None,
                    sizing: Default::default(),
                    trust: JobTrust::Private,
                },
                cost_s: None,
                uses: 1.0,
                decayed_at: folder.used,
            })
            .collect();
        let total = 10 * self.policy.quota.expect("a limit");
        let pass = Pass {
            df: Df {
                total,
                avail: total,
            },
            trash_pending: 0,
            idle: false,
            now: self.now,
        };
        for e in plan(&pass, &items, &pins, &self.policy) {
            let part = Part(e.id);
            let names: Vec<Name> = self.results.users(&part).map(|r| r.name.clone()).collect();
            for name in names {
                self.event(&Event::Evict { name });
            }
        }
        self.sweep();
    }

    fn sweep(&mut self) {
        let (named, read) = (self.results.parts(), self.read());
        self.disk
            .retain(|p, _| named.contains(&p) || read.contains(p));
    }

    fn deepest(&self) -> usize {
        let all = self.results.records().iter();
        all.map(|r| r.state.parts().count()).max().unwrap_or(0)
    }
}

// [D] (the user, 2026-12-28: a runner held 143 GB in one stack of 29 parts, and each job needed all of them) With a set
// depth, the old parts of a long line go while jobs run at every moment, so the runner keeps its limit; every build but the
// first is warm. With the depth of the mount alone, nothing of the line can go.
#[test]
fn a_long_line_of_builds_keeps_the_runner_under_its_total() {
    let limit = 60 * GB;
    let mut line = Line::new(Depth::of(64, 8), limit);
    for n in 0..60 {
        let far = line.build(n);
        assert_eq!(far, (n > 0).then_some(1), "build {n}: its start");
        assert!(line.deepest() <= 8, "build {n}: {} parts", line.deepest());
        let bytes = line.bytes();
        assert!(bytes <= limit, "build {n}: {bytes} of {limit} bytes");
    }
    let mut line = Line::new(Depth::of(64, 64), limit);
    for n in 0..30 {
        line.build(n);
    }
    assert!(line.bytes() > limit, "the row can fail");
}

// [D] (the desktop, 2026-12-28: two short tests that waited held 28 and 36 parts) A line of builds that goes on for weeks,
// with tests that wait or run for days over older builds. Such a test holds the parts that its build had, at most 8, and the
// flat folder that took their place; it does not stop the plan. The runner is under its limit after each step, no build is
// cold, and after the end of the tests nothing of theirs is left when the space is needed.
#[test]
fn tests_that_wait_for_days_do_not_stop_a_line_of_weeks() {
    let run = |depth: Depth, limit: u64| {
        let mut line = Line::new(depth, limit);
        let (mut most, mut over) = (0, 0);
        for n in 0..500 {
            let far = line.build(n);
            assert_eq!(far, (n > 0).then_some(1), "build {n}: its start");
            // one test in each 25 builds, there for 40: one or two at a time, over a build of any depth
            if n % 25 == 7 {
                most = most.max(line.test(n, n + 40));
            }
            over = over.max(line.bytes().saturating_sub(limit));
        }
        (line, most, over)
    };
    let limit = 130 * GB;
    let (line, most, over) = run(Depth::of(64, 8), limit);
    assert_eq!(over, 0, "bytes over the limit");
    assert!(most > 4 && most <= 8, "a test held {most} parts");
    let old = |p: &&Part| p.0.as_str() < "b0430";
    let left: Vec<&Part> = line.disk.keys().filter(old).collect();
    assert!(left.is_empty(), "of tests that ended: {left:?}");
    let (_, most, over) = run(Depth::of(64, 64), limit);
    assert!(most > 8 && over > 0, "the row can fail: {most}, {over}");
}
