//! test-pattern: pure (D): one line of many builds on one runner. Each build starts from the closest result, and after each
//! one come the books of a runner: the sync, the flat folder and the disk plan. The sizes and the clock are the test's.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::disk::plan::{Df, Pass, PlanPins, plan};
use crate::disk::policy::{DiskPolicy, builtin};
use crate::disk::value::Entry;
use crate::disk::{DiskItem, ItemKind};
use crate::model::{JobTrust, MachineRole};

const GB: u64 = 1_000_000_000;
/// What the files of one tree take, and what a build of the next tree writes.
const TREE: u64 = 20 * GB;
const CHANGE: u64 = 3 * GB;
const BUILDS: u64 = 60;

struct Line {
    results: Results,
    depth: Depth,
    policy: DiskPolicy,
    now: u64,
    /// The bytes of each part and its last use.
    disk: BTreeMap<Part, (u64, u64)>,
}

impl Line {
    fn new(depth: Depth) -> Line {
        Line {
            results: Results::default(),
            depth,
            policy: builtin(100 * GB, MachineRole::Dedicated),
            now: 1_000_000,
            disk: BTreeMap::new(),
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
        self.now += 3600;
        let name = Name::new(&format!("b{n:02}"), "target");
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
        self.disk.insert(own, (written, self.now));
        for p in from.iter().flat_map(|r| r.state.parts()) {
            self.disk.get_mut(p).expect("a part of a result").1 = self.now;
        }
        // the tests of the last tree still run
        self.keeps_its_total();
        self.now += 3600;
        self.event(&Event::End {
            name: name.clone(),
            source: n.to_string(),
            passed: true,
        });
        self.event(&Event::Needed {
            names: BTreeSet::from([name.clone()]),
        });
        let parts = self.results.owed_sync().into_iter().cloned().collect();
        self.event(&Event::Synced { parts });
        self.join();
        self.keeps_its_total();
        from.and_then(|r| match &r.state {
            State::Ready { source, .. } => far(source),
            _ => None,
        })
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
            let flat = Part(format!("{}.flat", from[0].0));
            // links: counted once more until the old parts go
            self.disk.insert(flat.clone(), (TREE, self.now));
            self.event(&Event::Flattened { name, from, flat });
        }
    }

    fn bytes(&self) -> u64 {
        self.disk.values().map(|(bytes, _)| bytes).sum()
    }

    /// What no record names goes, then what the disk plan takes.
    fn keeps_its_total(&mut self) {
        self.sweep();
        let spare = self.results.spare();
        let pins = PlanPins {
            active: self
                .disk
                .keys()
                .filter(|p| !spare.contains(p))
                .map(|p| p.0.clone())
                .collect(),
            ..PlanPins::default()
        };
        let items: Vec<Entry> = self
            .disk
            .iter()
            .map(|(p, (bytes, used))| Entry {
                item: DiskItem {
                    id: p.0.clone(),
                    kind: ItemKind::Output,
                    owner: "p".into(),
                    machine: String::new(),
                    bytes: *bytes,
                    last_used: *used,
                    created: *used,
                    name: None,
                    budget_bytes: None,
                    shared: 0,
                    family: None,
                    sizing: Default::default(),
                    trust: JobTrust::Private,
                },
                cost_s: None,
                uses: 1.0,
                decayed_at: *used,
            })
            .collect();
        let total = 100 * GB;
        let pass = Pass {
            df: Df {
                total,
                avail: total.saturating_sub(self.bytes()),
            },
            trash_pending: 0,
            idle: true,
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
        let named = self.results.parts();
        self.disk.retain(|p, _| named.contains(&p));
    }
}

// [D] (the user, 2026-12-28: a runner held 143 GB in one stack of 29 parts, and each job needed all of them) With a set
// depth, the old parts of a long line go while jobs run at every moment, so the runner keeps its total; every build but the
// first is warm. With the depth of the mount alone, nothing of the line can go.
#[test]
fn a_long_line_of_builds_keeps_the_runner_under_its_total() {
    let mut line = Line::new(Depth::of(64, 8));
    for n in 0..BUILDS {
        let far = line.build(n);
        assert_eq!(far, (n > 0).then_some(1), "build {n}: its start");
        let deepest = line.results.records().iter();
        let deepest = deepest.map(|r| r.state.parts().count()).max();
        assert!(deepest <= Some(8), "build {n}: {deepest:?} parts");
        let (bytes, total) = (line.bytes(), line.policy.total);
        assert!(bytes <= total, "build {n}: {bytes} of {total} bytes");
    }
    let mut line = Line::new(Depth::of(64, 64));
    for n in 0..BUILDS / 2 {
        line.build(n);
    }
    assert!(line.bytes() > line.policy.total, "the row can fail");
}
