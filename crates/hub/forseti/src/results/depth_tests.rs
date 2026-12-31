//! test-pattern: pure (D) and property (P): one line of many builds on one runner. Each build starts from the closest result,
//! and after each one come the books of a runner: the sync, the flat folder, the read of the sizes and the disk plan. The
//! files and the clock are the test's.

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use super::*;
use crate::disk::plan::{Df, Evict, Pass, PlanPins, plan_noted};
use crate::disk::policy::{DiskPolicy, builtin};
use crate::disk::value::Entry;
use crate::disk::{DiskItem, ItemKind, Sizing};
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
    /// What its last read said, and whether that is its size now.
    bytes: u64,
    read: bool,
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
    /// What the runner's luck comes from: how many sizes one look reads, and which joins fail. None: it reads all of them,
    /// and no join fails.
    dice: Option<u64>,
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
            dice: None,
        }
    }

    /// A number under N; none when nothing is left to luck.
    fn die(&mut self, n: u64) -> Option<u64> {
        let d = self.dice.as_mut()?;
        *d = d
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        Some((*d >> 33) % n)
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
            bytes: 0,
            read: false,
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
            // one that fails is tried again after the next build
            if self.die(4) == Some(0) {
                return;
            }
            let mut files = BTreeMap::new();
            // the top part comes first, and its file hides the ones of the same name under it
            for (file, by) in from.iter().flat_map(|p| &self.disk[p].files) {
                files.entry(*file).or_insert(*by);
            }
            self.flats += 1;
            let flat = Part(format!("{}.flat{}", from[0].0, self.flats));
            // the parts and the older flat folders have files of the new one
            for (p, f) in &mut self.disk {
                f.read &= f.flat.is_none() && !from.contains(p);
            }
            let folder = Folder {
                files,
                made: self.now,
                used: self.now,
                flat: Some(self.flats),
                bytes: 0,
                read: false,
            };
            self.disk.insert(flat.clone(), folder);
            self.event(&Event::Flattened { name, from, flat });
        }
    }

    /// The bytes of each folder as the runner counts them: a file that has a name in more than one counts at the last flat one.
    fn sizes(&self) -> BTreeMap<Part, u64> {
        let mut by_age: Vec<(&Part, &Folder)> = self.disk.iter().collect();
        by_age.sort_by_key(|(_, f)| std::cmp::Reverse(f.flat));
        let mut seen = BTreeSet::new();
        by_age
            .into_iter()
            .map(|(p, f)| {
                let own = f.files.iter().filter(|file| seen.insert(*file)).count();
                (p.clone(), own as u64 * GB)
            })
            .collect()
    }

    fn bytes(&self) -> u64 {
        self.sizes().values().sum()
    }

    /// One look of the runner at the sizes that are not read, the flat folders first.
    fn read_some(&mut self) {
        let sizes = self.sizes();
        let most = self.die(4).map_or(usize::MAX, |n| n as usize);
        let mut owed: Vec<(&Part, &mut Folder)> =
            self.disk.iter_mut().filter(|(_, f)| !f.read).collect();
        owed.sort_by_key(|(_, f)| std::cmp::Reverse(f.flat));
        for (p, f) in owed.into_iter().take(most) {
            (f.bytes, f.read) = (sizes[p], true);
        }
    }

    /// The parts that a job reads.
    fn read(&self) -> BTreeSet<Part> {
        let tests = self.tests.iter();
        tests.flat_map(|t| t.parts.iter().cloned()).collect()
    }

    /// What no record names goes, then what the disk plan takes, until every size is read and the plan takes nothing. Jobs
    /// run at every moment: the runner is never idle.
    fn keeps_its_limit(&mut self) {
        for _ in 0..1000 {
            self.sweep();
            self.read_some();
            let out = self.pass();
            for e in &out {
                let part = Part(e.id.clone());
                let names: Vec<Name> = self.results.users(&part).map(|r| r.name.clone()).collect();
                for name in names {
                    self.event(&Event::Evict { name });
                }
            }
            self.sweep();
            if out.is_empty() && self.disk.values().all(|f| f.read) {
                return;
            }
        }
        panic!("the books of the runner never end");
    }

    /// What a pass takes now. The total that it goes by is never under what the disk holds.
    fn pass(&self) -> Vec<Evict> {
        let spare = self.results.spare();
        let read = self.read();
        let held = |p: &&Part| !spare.contains(*p) || read.contains(*p);
        let ids = |parts: BTreeSet<&Part>| parts.into_iter().map(|p| p.0.clone()).collect();
        let ready = |r: &&Record| matches!(r.state, State::Ready { .. });
        let last = self.results.records().iter().rfind(ready);
        let pins = PlanPins {
            active: ids(self.disk.keys().filter(held).collect()),
            dead: ids(self.results.taken_over()),
            latest: ids(last.into_iter().flat_map(|r| r.state.parts()).collect()),
            ..PlanPins::default()
        };
        let items: Vec<Entry> = self
            .disk
            .iter()
            .map(|(p, folder)| Entry {
                item: DiskItem {
                    id: p.0.clone(),
                    kind: ItemKind::Output,
                    owner: "p".into(),
                    machine: String::new(),
                    bytes: folder.bytes,
                    last_used: folder.used,
                    created: folder.made,
                    name: None,
                    budget_bytes: None,
                    shared: 0,
                    family: None,
                    sizing: match folder.read {
                        true => Sizing::default(),
                        false => Sizing::Measuring,
                    },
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
        // a limit of nothing is over at every total that the plan goes by
        let none = DiskPolicy {
            quota: Some(0),
            ..self.policy.clone()
        };
        let (out, short) = plan_noted(&pass, &items, &pins, &none);
        // while a size is not read the plan goes by less than there is, never by more
        let all_read = items.iter().all(|e| e.item.sizing.settled());
        if all_read && (!out.is_empty() || !short.is_empty()) {
            let counted: u64 = items.iter().map(|e| e.item.bytes).sum();
            let real = self.bytes();
            assert!(counted >= real, "it goes by {counted} of {real} bytes");
        }
        plan_noted(&pass, &items, &pins, &self.policy).0
    }

    fn sweep(&mut self) {
        let (named, read) = (self.results.parts(), self.read());
        let mut flat_went = false;
        self.disk.retain(|p, f| {
            let stays = named.contains(&p) || read.contains(p);
            flat_went |= !stays && f.flat.is_some();
            stays
        });
        // the files that a flat folder counted for others count there
        if flat_went {
            for f in self.disk.values_mut() {
                f.read = false;
            }
        }
    }

    fn deepest(&self) -> usize {
        let all = self.results.records().iter();
        all.map(|r| r.state.parts().count()).max().unwrap_or(0)
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    // [P] (review of the flat folder, 2026-12-28: the total was far too low between two reads) The sizes come late, some at a
    // time, and joins fail. At no look does the plan go by a total under what the disk holds, no build is cold, and the
    // runner is under its limit each time that all sizes are read.
    #[test]
    fn sizes_that_come_late_and_joins_that_fail_never_make_the_total_too_low(seed in any::<u64>()) {
        let limit = 80 * GB;
        let mut line = Line::new(Depth::of(64, 8), limit);
        line.dice = Some(seed);
        for n in 0..60 {
            let far = line.build(n);
            prop_assert!(n == 0 || far.is_some(), "build {n} is cold");
            prop_assert!(line.deepest() <= 8, "build {n}: {} parts", line.deepest());
            let bytes = line.bytes();
            prop_assert!(bytes <= limit, "build {n}: {bytes} of {limit} bytes");
        }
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
