//! The pass records (`runtime.db` table `pass_records`, migration 17): "this unit of this stage passed at this key", the
//! result cache's equal for any toolchain (`docs/develop/check.md`). Pure: the queue holds the store under its own lock
//! and persists what [`Records::take_changes`] returns. The key and the plan are [`forseti::passkey`]'s.
//!
//! - **Written only on a pass, by a `mine` runner.** A record a shared or cloud runner made never counts: its
//!   machine is in the row, and a lookup asks the caller whether that machine is the user's own.
//! - **A hit sets `last_hit`.** A record unused for [`forseti::passkey::PRUNE_DAYS`] days is pruned.

use std::collections::BTreeMap;

use forseti::Role;

/// One record: a unit of a stage passed at a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub stage: String,
    pub key: String,
    pub unit: String,
    pub project: String,
    pub role: Role,
    /// The runner that ran it.
    pub machine: String,
    /// The commit the tree was frozen from, and whether it had uncommitted changes.
    pub commit: String,
    pub dirty: bool,
    pub tag: Option<String>,
    /// How many tests the unit ran.
    pub tests: u32,
    pub at: u64,
    pub last_hit: u64,
}

/// What a lookup asks.
#[derive(Clone, Copy, Debug)]
pub struct Want<'a> {
    pub stage: &'a str,
    pub key: &'a str,
    pub unit: &'a str,
    pub project: &'a str,
    pub role: Role,
}

/// A change the queue persists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Put(Record),
    Hit {
        stage: String,
        key: String,
        unit: String,
        project: String,
        role: Role,
        at: u64,
    },
    Drop {
        stage: String,
        key: String,
        unit: String,
        project: String,
        role: Role,
    },
}

type RowKey = (String, String, String, String, String);

fn row_key(r: &Record) -> RowKey {
    (
        r.stage.clone(),
        r.key.clone(),
        r.unit.clone(),
        r.project.clone(),
        r.role.name().to_string(),
    )
}

fn want_key(w: &Want) -> RowKey {
    (
        w.stage.to_string(),
        w.key.to_string(),
        w.unit.to_string(),
        w.project.to_string(),
        w.role.name().to_string(),
    )
}

/// The records in memory.
#[derive(Default)]
pub struct Records {
    rows: BTreeMap<RowKey, Record>,
    changes: Vec<Change>,
}

impl Records {
    /// The rows read back at the hub's start.
    pub fn load(rows: Vec<Record>) -> Records {
        let rows = rows.into_iter().map(|r| (row_key(&r), r)).collect();
        Records {
            rows,
            changes: Vec::new(),
        }
    }

    /// Keep REC. The caller wrote it after a pass; a record by a machine that is not the user's own is refused (false):
    /// nothing a shared runner says may count.
    pub fn put(&mut self, rec: Record, mine: &dyn Fn(&str) -> bool) -> bool {
        if !mine(&rec.machine) {
            return false;
        }
        self.rows.insert(row_key(&rec), rec.clone());
        self.changes.push(Change::Put(rec));
        true
    }

    /// The time (`at`) of WANT's record, when one exists and its runner is the user's own; a hit sets `last_hit`.
    pub fn lookup(&mut self, want: &Want, now: u64, mine: &dyn Fn(&str) -> bool) -> Option<u64> {
        let rec = self.rows.get_mut(&want_key(want))?;
        if !mine(&rec.machine) {
            return None;
        }
        rec.last_hit = now;
        self.changes.push(Change::Hit {
            stage: want.stage.to_string(),
            key: want.key.to_string(),
            unit: want.unit.to_string(),
            project: want.project.to_string(),
            role: want.role,
            at: now,
        });
        Some(rec.at)
    }

    /// Whether WANT has a record, without counting it as a hit.
    pub fn peek(&self, want: &Want, mine: &dyn Fn(&str) -> bool) -> Option<u64> {
        let rec = self.rows.get(&want_key(want))?;
        mine(&rec.machine).then_some(rec.at)
    }

    /// Drop the records unused for 14 days; how many went.
    pub fn prune(&mut self, now: u64) -> usize {
        let old: Vec<Record> = self
            .rows
            .values()
            .filter(|r| forseti::passkey::prunable(r.last_hit, now))
            .cloned()
            .collect();
        for r in &old {
            self.rows.remove(&row_key(r));
            self.changes.push(Change::Drop {
                stage: r.stage.clone(),
                key: r.key.clone(),
                unit: r.unit.clone(),
                project: r.project.clone(),
                role: r.role,
            });
        }
        old.len()
    }

    /// How many records there are.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// What changed since the last call, for the queue to persist.
    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600;

    fn rec(stage: &str, key: &str, unit: &str, machine: &str, at: u64) -> Record {
        Record {
            stage: stage.into(),
            key: key.into(),
            unit: unit.into(),
            project: "p".into(),
            role: Role::Author,
            machine: machine.into(),
            commit: "c1".into(),
            dirty: false,
            tag: None,
            tests: 3,
            at,
            last_hit: at,
        }
    }

    fn want<'a>(stage: &'a str, key: &'a str, unit: &'a str) -> Want<'a> {
        Want {
            stage,
            key,
            unit,
            project: "p",
            role: Role::Author,
        }
    }

    fn mine(m: &str) -> bool {
        m == "desk"
    }

    // [D] pure
    #[test]
    fn a_record_from_a_shared_runner_never_counts() {
        let mut r = Records::default();
        assert!(!r.put(rec("nextest", "k1", "a", "cloud-1", 10), &mine));
        assert!(r.is_empty());
        assert_eq!(r.lookup(&want("nextest", "k1", "a"), 20, &mine), None);
        // a record the user's own runner made counts
        assert!(r.put(rec("nextest", "k1", "a", "desk", 10), &mine));
        assert_eq!(r.lookup(&want("nextest", "k1", "a"), 20, &mine), Some(10));
        // and one a loaded row says a shared runner made (the user's setting moved) does not
        let mut r = Records::load(vec![rec("nextest", "k1", "a", "cloud-1", 10)]);
        assert_eq!(r.lookup(&want("nextest", "k1", "a"), 20, &mine), None);
    }

    // [D] pure: a record is the stage, the key, the unit, the project and the role together
    #[test]
    fn a_record_answers_only_its_own_stage_key_unit_project_and_role() {
        let mut r = Records::default();
        assert!(r.put(rec("nextest", "k1", "a", "desk", 10), &mine));
        assert!(r.peek(&want("nextest", "k1", "a"), &mine).is_some());
        assert!(r.peek(&want("clippy", "k1", "a"), &mine).is_none());
        assert!(r.peek(&want("nextest", "k2", "a"), &mine).is_none());
        assert!(r.peek(&want("nextest", "k1", "b"), &mine).is_none());
        let other_project = Want {
            project: "q",
            ..want("nextest", "k1", "a")
        };
        assert!(r.peek(&other_project, &mine).is_none());
        let gate = Want {
            role: Role::Gate,
            ..want("nextest", "k1", "a")
        };
        assert!(r.peek(&gate, &mine).is_none());
    }

    // [D] pure: a hit sets `last_hit`, a peek does not; the changes say what to persist
    #[test]
    fn a_hit_sets_last_hit_and_the_changes_say_what_to_persist() {
        let mut r = Records::default();
        assert!(r.put(rec("nextest", "k1", "a", "desk", 10), &mine));
        let first = r.take_changes();
        assert!(matches!(first.as_slice(), [Change::Put(p)] if p.key == "k1"));
        assert!(r.take_changes().is_empty());
        r.peek(&want("nextest", "k1", "a"), &mine);
        assert!(r.take_changes().is_empty());
        r.lookup(&want("nextest", "k1", "a"), 99, &mine);
        assert!(matches!(
            r.take_changes().as_slice(),
            [Change::Hit { at: 99, unit, .. }] if unit == "a"
        ));
    }

    // [D] pure: records unused for 14 days are pruned, and the prune is a change to persist
    #[test]
    fn records_unused_for_14_days_are_pruned() {
        let mut r = Records::default();
        assert!(r.put(rec("nextest", "old", "a", "desk", 100 * DAY), &mine));
        assert!(r.put(rec("nextest", "used", "a", "desk", 100 * DAY), &mine));
        r.take_changes();
        // `used` was hit on day 110
        r.lookup(&want("nextest", "used", "a"), 110 * DAY, &mine);
        r.take_changes();
        assert_eq!(r.prune(115 * DAY), 1);
        assert_eq!(r.len(), 1);
        assert!(r.peek(&want("nextest", "used", "a"), &mine).is_some());
        assert!(r.peek(&want("nextest", "old", "a"), &mine).is_none());
        assert!(matches!(
            r.take_changes().as_slice(),
            [Change::Drop { key, .. }] if key == "old"
        ));
        assert_eq!(r.prune(115 * DAY), 0);
    }

    fn unit(name: &str, dir: &str, deps: &[&str]) -> forseti::passkey::UnitDef {
        forseti::passkey::UnitDef {
            name: name.into(),
            dir: dir.into(),
            deps: deps.iter().map(|d| d.to_string()).collect(),
        }
    }

    fn recorded(
        report: &str,
        units: &[forseti::passkey::UnitDef],
        record: &[&str],
        exit: i32,
    ) -> Vec<(String, u32)> {
        let parsed = sleipnir::linux::parse::parse(
            &sleipnir::linux::parse::Parser::Junit,
            report.as_bytes(),
        );
        let rows = forseti::passkey::unit_rows(&parsed.rows, units);
        let record: Vec<String> = record.iter().map(|s| s.to_string()).collect();
        forseti::passkey::recordable(
            &record,
            &forseti::passkey::Outcome {
                exit,
                ok_exits: &[4],
                rows: &rows,
            },
        )
    }

    const DRGNX_PACK: &str = include_str!("../../../../../.drgnx/jobs.toml");
    const METADATA: &str = include_str!("../../../../../test/fixtures/passkey/metadata.json");
    const TREE: &str = include_str!("../../../../../test/fixtures/passkey/tree.txt");
    const SHELL_CACHE: &str = include_str!("../../../../../test/fixtures/passkey/cache.txt");

    fn fixture_tree() -> Vec<(String, String)> {
        TREE.lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .filter_map(|l| l.split_once(' '))
            .map(|(p, b)| (p.to_string(), b.to_string()))
            .collect()
    }

    // [D] pure: on a fixture workspace of four crates with one edited, drgnx's file runs the packages the shell's cache
    // ran (`test/fixtures/passkey/cache.txt` is what `tooling/drgnx-check.sh` prints for that edit)
    #[test]
    fn the_same_packages_run_as_drgnx_check_would() {
        use forseti::passkey::{self, Extras, PlanIn, StageKey, UnitDef};
        let pack = vordr::jobs::load(DRGNX_PACK, vordr::jobs::FILE).unwrap();
        let units: Vec<UnitDef> = vordr::units::cargo_metadata::read(METADATA)
            .unwrap()
            .into_iter()
            .map(|u| UnitDef {
                name: u.name,
                dir: u.dir,
                deps: u.deps,
            })
            .collect();
        let before = fixture_tree();
        let mut after = before.clone();
        for (p, b) in &mut after {
            if p == "crates/hub/core/src/lib.rs" {
                *b = "b9999".into();
            }
        }
        let has_dialect = vordr::preset::builtin("cargo")
            .and_then(|p| p.units)
            .and_then(|u| u.dialect)
            .is_some();
        let mut lines = vec![];
        for stage in ["clippy", "build", "nextest"] {
            let e = pack.entry(stage).unwrap();
            let canon = pack.resolve(stage).unwrap();
            let select_all = matches!(
                canon.get("split-select"),
                Some(forseti::Canon::Str(s)) if s == "all"
            );
            let sk = StageKey {
                stage,
                options: "",
                platform: "linux-x64",
                entry_hash: "e",
                inputs: &e.inputs,
                key_ignore: &e.key_ignore,
            };
            let old = passkey::unit_keys(&sk, &units, &before, &Extras::default());
            let new = passkey::unit_keys(&sk, &units, &after, &Extras::default());
            let mut r = Records::default();
            for (unit, key) in &old {
                let mut one = rec(stage, key, unit, "desk", 10);
                one.project = "drgnx".into();
                assert!(r.put(one, &mine));
            }
            let look = |u: &str, k: &str| {
                r.peek(
                    &Want {
                        stage,
                        key: k,
                        unit: u,
                        project: "drgnx",
                        role: Role::Author,
                    },
                    &mine,
                )
            };
            let plan = passkey::plan(&PlanIn {
                keys: Some(&new),
                fresh: false,
                filtered: false,
                max_age: None,
                now: 100,
                has_dialect,
                select_all,
                have: &look,
            });
            let passkey::Plan::Run { select, record } = plan else {
                panic!("{stage}: nothing runs after an edit: {plan:?}");
            };
            let mut ran = select.unwrap_or(record);
            ran.sort();
            lines.push(passkey::cache_line(stage, units.len() - ran.len(), &ran));
        }
        assert_eq!(lines.join("\n") + "\n", SHELL_CACHE);
    }

    // [D] pure: nextest's JUnit: the crate before `::` owns the row; a red run still records the crates that passed
    #[test]
    fn a_red_nextest_run_records_its_green_crates() {
        let report = r#"<testsuites name="nextest-run">
          <testsuite name="alpha::bin/alpha" tests="2">
            <testcase name="tests::one" classname="alpha::bin/alpha"/>
            <testcase name="tests::two" classname="alpha::bin/alpha"/>
          </testsuite>
          <testsuite name="beta" tests="2">
            <testcase name="tests::good" classname="beta"/>
            <testcase name="tests::bad" classname="beta"><failure message="assertion failed">boom</failure></testcase>
          </testsuite>
        </testsuites>"#;
        let units = [
            unit("alpha", "crates/alpha", &[]),
            unit("beta", "crates/beta", &["alpha"]),
        ];
        assert_eq!(
            recorded(report, &units, &["alpha", "beta"], 100),
            vec![("alpha".to_string(), 2)]
        );
    }

    // [D] pure: gotestsum's JUnit: the package is the classname; a red run records the packages that passed
    #[test]
    fn a_red_gotestsum_run_records_its_green_packages() {
        let report = r#"<testsuites>
          <testsuite name="example.com/m/pkg/x" tests="2">
            <testcase classname="pkg/x" name="TestA"/>
            <testcase classname="pkg/x" name="TestB"/>
          </testsuite>
          <testsuite name="example.com/m/pkg/y" tests="1">
            <testcase classname="pkg/y" name="TestC"><failure message="Failed"/></testcase>
          </testsuite>
        </testsuites>"#;
        let units = [
            unit("pkg/x", "pkg/x", &[]),
            unit("pkg/y", "pkg/y", &["pkg/x"]),
        ];
        assert_eq!(
            recorded(report, &units, &["pkg/x", "pkg/y"], 1),
            vec![("pkg/x".to_string(), 2)]
        );
    }
}
