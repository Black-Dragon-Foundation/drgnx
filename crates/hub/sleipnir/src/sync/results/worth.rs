//! What the disk plan knows of the parts of ended builds: which ones no job can start from any more, and the role that
//! each one was built for.

use std::collections::{BTreeMap, BTreeSet};

use forseti::Role;
use forseti::disk::plan::PlanPins;
use forseti::results::{Record, Results, State};

use super::item_id;
use crate::sync::outputs::TOOLCHAIN_PIN;

/// The parts of the results, by their item ids.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Worth {
    /// The parts of superseded toolchains only: no job starts from one again. And the parts whose files a flat folder has
    /// ([`Results::taken_over`]). The plan takes them before any other item (`PlanPins::dead`).
    pub dead: BTreeSet<String>,
    /// The parts of the newest result of each stage (role, toolchain, output and share), without the dead ones: the plan takes
    /// them last (`PlanPins::latest`). The newest that passed, whichever worktree made it and whatever its lock files: with it, the stage's next build is not cold.
    pub latest: BTreeSet<String>,
    /// The role of each part (`PlanPins::roles`).
    pub roles: BTreeMap<String, Role>,
}

/// The words of a partition (`<project>/<trust>/<role>/<toolchain>[~<lock hash>]/<output>`).
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Words<'a> {
    /// The partition with no toolchain: the jobs that share it use one toolchain after another.
    line: [&'a str; 4],
    /// The bare hex of the toolchain; none: a job of no toolchain (a host stage).
    toolchain: Option<String>,
}

impl Words<'_> {
    fn of(r: &Record) -> Option<Words<'_>> {
        let words: Vec<&str> = r.place.partition.split('/').collect();
        let [project, trust, role, toolchain, output] = words[..] else {
            return None;
        };
        let bare = toolchain.split_once('~').map_or(toolchain, |(t, _)| t);
        let hex = ["sha256%3A", "sha256:"]
            .iter()
            .find_map(|p| bare.strip_prefix(p))
            .unwrap_or(bare);
        Some(Words {
            line: [project, trust, role, output],
            // `%` is the component of an empty name
            toolchain: (hex != "%").then(|| hex.to_string()),
        })
    }

    fn role(&self) -> Option<Role> {
        [Role::Author, Role::Gate]
            .into_iter()
            .find(|r| r.name() == self.line[2])
    }
}

/// What the plan knows of the parts of RESULTS. A toolchain is live when a running or queued job names it (PINS), or when
/// the newest build of the same project, trust, role and output used it: a runner with no job names no toolchain, and the
/// next run still starts from what was built last.
pub fn worth(results: &Results, pins: &PlanPins) -> Worth {
    let named: BTreeSet<String> = [&pins.active, &pins.queued, &pins.user]
        .into_iter()
        .flatten()
        .filter_map(|id| id.strip_prefix(TOOLCHAIN_PIN))
        .map(|t| t.strip_prefix("sha256:").unwrap_or(t).to_string())
        .collect();
    let known: Vec<(&Record, Words)> = results
        .records()
        .iter()
        .filter_map(|r| Some((r, Words::of(r)?)))
        .collect();
    let mut newest: BTreeMap<[&str; 4], (u64, &String)> = BTreeMap::new();
    for (r, words) in &known {
        let Some(toolchain) = &words.toolchain else {
            continue;
        };
        let last = newest.entry(words.line).or_insert((r.seq, toolchain));
        if r.seq > last.0 {
            *last = (r.seq, toolchain);
        }
    }
    let mut out = Worth::default();
    let mut kept = BTreeSet::new();
    for (r, words) in &known {
        let last = newest.get(&words.line).map(|(_, t)| *t);
        let toolchain = words.toolchain.as_ref();
        let dead = toolchain.is_some_and(|t| !named.contains(t) && last != Some(t));
        for part in r.state.parts() {
            let id = item_id(&part.0);
            if let Some(role) = words.role() {
                out.roles.insert(id.clone(), role);
            }
            if dead { &mut out.dead } else { &mut kept }.insert(id);
        }
    }
    out.dead.retain(|id| !kept.contains(id));
    let taken_over = results.taken_over();
    out.dead
        .extend(taken_over.into_iter().map(|p| item_id(&p.0)));
    // the newest that passed; the newest of all only where none passed: a red build may have made next to nothing
    let rank = |r: &Record| (matches!(r.state, State::Ready { passed: true, .. }), r.seq);
    let mut last: BTreeMap<(&Words, &str), &Record> = BTreeMap::new();
    for (r, words) in &known {
        if matches!(r.state, State::Ready { .. }) {
            let of = last.entry((words, &r.place.share)).or_insert(r);
            if rank(r) > rank(of) {
                *of = r;
            }
        }
    }
    let parts = last.values().flat_map(|r| r.state.parts());
    out.latest = parts.map(|p| item_id(&p.0)).collect();
    out.latest.retain(|id| !out.dead.contains(id));
    out
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D)

    use forseti::results::{Event, Name, Part, Place};

    use super::*;

    /// The results of one build of each of JOBS, in this order: its name and its partition. One whose name starts with `red`
    /// did not pass.
    fn results(jobs: &[(&str, &str)]) -> Results {
        let mut all = Results::default();
        for (job, partition) in jobs {
            let name = Name::new(job, "target");
            all.transition(&Event::Begin {
                name: name.clone(),
                place: Place {
                    partition: partition.to_string(),
                    share: "objects".into(),
                },
                key: String::new(),
                own: Part(job.to_string()),
                from: None,
            })
            .unwrap();
            all.transition(&Event::End {
                name,
                source: "s".into(),
                passed: !job.starts_with("red"),
            })
            .unwrap();
        }
        all
    }

    // [D] (the proof run of 2026-12-13: 109 GB of the last image sat over the quota) A new image has a new toolchain, and no
    // job starts from what the old one built. Those parts are the first to go, unless a job still names the old toolchain. The
    // newest build of each role and output says what is live on a runner with no job.
    #[test]
    fn the_parts_of_a_superseded_toolchain_are_dead() {
        let all = results(&[
            ("old", "p/private/author/sha256%3Aaa/target"),
            ("gate", "p/private/gate/sha256%3Aaa/target"),
            ("new", "p/private/author/sha256%3Abb~c0/target"),
            ("host", "p/private/author/%/target"),
        ]);
        let ids = |jobs: &[&str]| jobs.iter().map(|j| item_id(j)).collect::<BTreeSet<_>>();
        let mut pins = PlanPins::default();
        let idle = worth(&all, &pins);
        assert_eq!(idle.dead, ids(&["old"]));
        assert_eq!(
            idle.latest,
            ids(&["gate", "new", "host"]),
            "a dead one is no start"
        );
        assert_eq!(idle.roles[&item_id("gate")], Role::Gate);
        assert_eq!(idle.roles[&item_id("new")], Role::Author);
        pins.queued.insert(format!("{TOOLCHAIN_PIN}sha256:aa"));
        assert_eq!(worth(&all, &pins).dead, ids(&[]));
    }

    // [D] The newest build of each stage that passed, by its role, toolchain and share, and no older one, one of
    // other lock files included; a red one only where none passed.
    #[test]
    fn the_newest_result_of_each_stage_is_the_latest() {
        let line = "p/private/author/sha256%3Aaa/target";
        let all = results(&[
            ("one", line),
            ("old-lock", "p/private/author/sha256%3Aaa~c0/target"),
            ("gate", "p/private/gate/sha256%3Aaa/target"),
            ("two", line),
            ("red", line),
            ("red-only", "p/private/gate/%/target"),
        ]);
        let got = worth(&all, &PlanPins::default());
        assert_eq!(got.latest, ["gate", "two", "red-only"].map(item_id).into());
        assert!(got.dead.is_empty());
    }

    // [D] After a join the old parts go before anything that a build can still use: their files are in the flat folder.
    #[test]
    fn the_parts_that_a_flat_folder_took_over_are_dead() {
        let mut all = results(&[("one", "p/private/author/%/target")]);
        let (two, one) = (Name::new("two", "target"), Name::new("one", "target"));
        let part = |p: &str| Part(p.to_string());
        for e in [
            Event::Begin {
                name: two.clone(),
                place: all.records()[0].place.clone(),
                key: String::new(),
                own: part("two"),
                from: Some(one),
            },
            Event::End {
                name: two.clone(),
                source: "s".into(),
                passed: true,
            },
            Event::Synced {
                parts: vec![part("one"), part("two")],
            },
            Event::Flattened {
                name: two,
                from: vec![part("two"), part("one")],
                flat: part("flat"),
            },
        ] {
            all.transition(&e).unwrap();
        }
        let got = worth(&all, &PlanPins::default());
        assert_eq!(got.dead, [item_id("one")].into());
        assert_eq!(got.latest, [item_id("flat")].into());
    }
}
