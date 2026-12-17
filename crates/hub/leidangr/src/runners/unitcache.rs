//! A stage's pass records on the hub's side of a runner's job (`docs/develop/testing.md`, "Pass records for job packs"). The runner
//! lists the stage's units inside the job's own container (`units-ask`) and sends the listing back (`units`); the hub
//! keys every unit ([`forseti::passkey`]), asks its records, and answers with the command to run in place of the
//! job's own (`units-plan`): the units without a record, or a no-op when every unit has one. At the job's end the
//! passed units are recorded. Pure: the queue holds the state and the store.
//!
//! A job the cache cannot serve (no listing, a reader that fails, a restarted hub that lost the frozen tree's files)
//! answers `none`: the runner runs the job whole and nothing is recorded.

use std::collections::BTreeMap;
use std::sync::Arc;

use forseti::dialect;
use forseti::passkey::{self, Extras, Plan, PlanIn, TreeFile, UnitDef};
use forseti::stage::{KeyCfg, StageId};
use forseti::{Canon, Row, RowVerdict};
use serde::{Deserialize, Serialize};

use super::queue::ROWS;

/// What a stage with a `units` listing keeps for its pass records. It rides in the job's pack entry, so a restart keeps
/// the config; the frozen tree's files do not ride in the job's row: the job store keeps them beside it (`job_units`,
/// [`crate::runners::job::Store::unit_files`]), and the hub reads them when the runner lists the units.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UnitCache {
    /// The stage's `[units]` command, run in the job's container.
    pub list: Vec<String>,
    /// The reader of its output (`vordr::units::Reader`'s names).
    pub reader: String,
    /// The selector dialect that renders a selection of units (none: the stage runs whole).
    pub dialect: Option<String>,
    pub select_all: bool,
    pub max_age: Option<u64>,
    pub ok_exits: Vec<i32>,
    /// The job's command with `{rows}` kept where a selection goes.
    pub template: Vec<String>,
    /// The check asked for rows (`STAGE=A,B`): the stage never skips or records.
    pub filtered: bool,
    /// The tree the keys are of (the frozen tree's key): what the unit list is stored under.
    pub tree_key: String,
    /// The files (path, mode, git blob id) of the frozen tree's files, for the keys; not in the job's row (the store's `job_units`).
    #[serde(skip)]
    pub files: Option<Arc<Vec<TreeFile>>>,
}

/// What a listed stage ran, kept until its job ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub units: Vec<UnitDef>,
    pub keys: BTreeMap<String, String>,
    /// The units a pass records.
    pub record: Vec<String>,
    /// The units that had a record (the stage's `cached` count).
    pub cached: Vec<String>,
    /// A traced stage: the fixed part the lookup used (every unit's key is this one value); none: none was made.
    pub fixed: Option<String>,
}

/// The hub's answer to `units`: the command to run (none: the job as it is) and what to keep for the job's end.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    pub argv: Option<Vec<String>>,
    /// Every unit has a record: nothing runs, and the attempt passes without its row expectations.
    pub skip: bool,
    pub run: Option<Run>,
}

impl Answer {
    fn off() -> Answer {
        Answer {
            argv: None,
            skip: false,
            run: None,
        }
    }
}

fn strs(c: &Canon) -> Vec<String> {
    match c {
        Canon::List(l) => l
            .iter()
            .filter_map(|x| match x {
                Canon::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

fn pairs(c: Option<&Canon>) -> Vec<(String, String)> {
    match c {
        Some(Canon::List(l)) => l
            .iter()
            .filter_map(|x| match x {
                Canon::List(p) => match p.as_slice() {
                    [Canon::Str(a), Canon::Str(b)] => Some((a.clone(), b.clone())),
                    _ => None,
                },
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

impl UnitCache {
    /// The cache of the stage CANON resolves to: its `units` table's command and reader, or none for a stage that lists
    /// no units (its one unit is the project). `None` only for a `units` table without a reader. TEMPLATE is the
    /// stage's command with `{rows}` kept; FILES the frozen tree's listing under TREE_KEY. The key material is the
    /// stage's identity's ([`key_cfg`]), not kept here.
    pub fn of(
        canon: &Canon,
        template: &[String],
        filtered: bool,
        tree_key: &str,
        files: Arc<Vec<TreeFile>>,
    ) -> Option<UnitCache> {
        // a stage with no `units` listing has the one unit, the project: nothing to list
        let units = canon.get("units");
        let list = units
            .and_then(|u| u.get("command"))
            .map(strs)
            .unwrap_or_default();
        let reader = match units.and_then(|u| u.get("reader")) {
            Some(Canon::Str(s)) => s.clone(),
            _ if list.is_empty() => "lines".to_string(),
            _ => return None,
        };
        let dialect = match units.and_then(|u| u.get("dialect")) {
            Some(Canon::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let str_of = |k: &str| match canon.get(k) {
            Some(Canon::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let ok_exits = match canon.get("results").and_then(|r| r.get("pass-exits")) {
            Some(Canon::List(l)) => l
                .iter()
                .filter_map(|x| match x {
                    Canon::Int(n) => i32::try_from(*n).ok(),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        };
        Some(UnitCache {
            list,
            reader,
            dialect,
            select_all: str_of("split-select").as_deref() == Some("all"),
            // the gate's `max-age` of the stage, set by the check that plans the job
            max_age: None,
            ok_exits,
            template: template.to_vec(),
            filtered,
            tree_key: tree_key.to_string(),
            files: Some(files),
        })
    }

    /// The key of every unit of UNITS at this tree, by the stage's identity ID.
    pub fn keys(&self, id: &StageId, units: &[UnitDef]) -> Option<BTreeMap<String, String>> {
        Some(id.unit_keys(units, self.files.as_ref()?))
    }
}

/// The key material of a stage's identity: the files its `inputs` and `key-ignore` pick and the extras its resolved
/// CANON adds. LISTS: the stage has a `units` command.
pub fn key_cfg(canon: &Canon, inputs: &[String], key_ignore: &[String], lists: bool) -> KeyCfg {
    KeyCfg {
        lists,
        inputs: inputs.to_vec(),
        key_ignore: key_ignore.to_vec(),
        extras: Extras {
            deps: pairs(canon.get("key-extra-deps")),
            global_dirs: canon.get("key-global-dirs").map(strs).unwrap_or_default(),
            files: extra_files(canon),
        },
    }
}

/// The files that are in every unit's key whatever the stage's `inputs` say: its `key-extra-files`, and each argv word of
/// its `run` (a word that names a tree file is a script or a config the stage runs, so an edit of it moves every unit; a
/// word that names no tree file matches nothing). The rule is generic: no word is known to be a script.
fn extra_files(canon: &Canon) -> Vec<String> {
    fn words(c: &Canon, out: &mut Vec<String>) {
        match c {
            Canon::Str(s) => out.push(s.clone()),
            Canon::List(l) => l.iter().for_each(|x| words(x, out)),
            _ => {}
        }
    }
    let mut files = canon.get("key-extra-files").map(strs).unwrap_or_default();
    if let Some(run) = canon.get("run") {
        words(run, &mut files);
    }
    files
}

/// The hash of a stage's resolved CANON (its tools, `env`, command and dialect are in it).
pub fn entry_hash(canon: &Canon) -> String {
    passkey::entry_hash(&format!("{canon:?}"))
}

/// The units TEXT lists. The runner's listing is always the generic `lines` format (`NAME DIR DEP…`): no reader is
/// named after a tool, so READER must be `lines`.
pub fn read_units(reader: &str, text: &str) -> villa::Result<Vec<UnitDef>> {
    if reader != "lines" {
        return Err(villa::Error::invalid(format!(
            "the reader `{reader}` cannot read a listing a runner sends: a stage's `units` command prints `lines`"
        )));
    }
    let units = vordr::units::lines::read(text)?;
    Ok(units
        .into_iter()
        .map(|u| UnitDef {
            name: u.name,
            dir: u.dir,
            deps: u.deps,
        })
        .collect())
}

/// The command of a stage run whole: its template without the `{rows}` item.
fn whole(template: &[String]) -> Vec<String> {
    template.iter().filter(|a| *a != ROWS).cloned().collect()
}

/// The answer to a runner's listing TEXT of stage STAGE: the keys, the records (HAVE gives the `at` of the usable record
/// of a unit at a key), and the command to run. FRESH is `--fresh`.
pub fn answer(
    uc: &UnitCache,
    id: &StageId,
    text: &str,
    fresh: bool,
    now: u64,
    have: &dyn Fn(&str, &str) -> Option<u64>,
) -> Answer {
    answer_at(uc, id, text, fresh, now, have, None)
}

/// [`answer`] for a runner whose key facts are FACTS (none: not known). A traced stage's key of every unit is its fixed
/// part at those facts, and HAVE then asks for a manifest under it. With no facts no lookup is made: every unit runs
/// and is recorded.
pub fn answer_at(
    uc: &UnitCache,
    id: &StageId,
    text: &str,
    fresh: bool,
    now: u64,
    have: &dyn Fn(&str, &str) -> Option<u64>,
    facts: Option<&BTreeMap<String, String>>,
) -> Answer {
    if uc.filtered {
        return Answer::off();
    }
    let Ok(units) = read_units(&uc.reader, text) else {
        return Answer::off();
    };
    let traced = id.recorded.is_some();
    let fixed = facts.and_then(|f| id.fixed_part(f));
    let keys = if traced {
        units
            .iter()
            .map(|u| (u.name.clone(), fixed.clone().unwrap_or_default()))
            .collect()
    } else {
        let Some(keys) = uc.keys(id, &units) else {
            return Answer::off();
        };
        keys
    };
    let none = |_: &str, _: &str| None;
    let have: &dyn Fn(&str, &str) -> Option<u64> = if traced && fixed.is_none() {
        &none
    } else {
        have
    };
    let plan = passkey::plan(&PlanIn {
        keys: Some(&keys),
        fresh,
        filtered: false,
        max_age: if traced { None } else { uc.max_age },
        now,
        has_dialect: uc.dialect.is_some(),
        select_all: uc.select_all,
        have,
    });
    let hit = |u: &str| keys.get(u).is_some_and(|k| have(u, k).is_some());
    let (argv, record) = match plan {
        Plan::Off => return Answer::off(),
        // nothing runs: the attempt passes as it is
        Plan::Cached => {
            let cached = units.iter().map(|u| u.name.clone()).collect();
            return Answer {
                argv: None,
                skip: true,
                run: Some(Run {
                    units,
                    keys,
                    record: vec![],
                    cached,
                    fixed: fixed.clone(),
                }),
            };
        }
        Plan::Run {
            select: None,
            record,
        } => (whole(&uc.template), record),
        Plan::Run {
            select: Some(chosen),
            record,
        } => {
            let pairs: Vec<(String, String)> = units
                .iter()
                .filter(|u| chosen.contains(&u.name))
                .map(|u| (u.name.clone(), u.dir.clone()))
                .collect();
            let selector = uc
                .dialect
                .as_deref()
                .and_then(|d| dialect::by_name(d).ok())
                .and_then(|d| d.unit_selector(&pairs).ok());
            let (Some(items), true) = (selector, uc.template.iter().any(|a| a == ROWS)) else {
                return Answer::off();
            };
            let mut out = vec![];
            for a in &uc.template {
                if a == ROWS {
                    out.extend(items.iter().cloned());
                } else {
                    out.push(a.clone());
                }
            }
            (out, record)
        }
    };
    let cached = if fresh {
        vec![]
    } else {
        units
            .iter()
            .map(|u| u.name.clone())
            .filter(|u| !record.contains(u) && hit(u))
            .collect()
    };
    Answer {
        argv: Some(argv),
        skip: false,
        run: Some(Run {
            units,
            keys,
            record,
            cached,
            fixed,
        }),
    }
}

/// The units RUN records for a job that ended as PASSED (with the exit code EXIT), from its ROWS: each unit's key and
/// test count.
pub fn recordable(
    run: &Run,
    rows: &[Row],
    passed: bool,
    ok_exits: &[i32],
) -> Vec<(String, String, u32)> {
    let by_unit = passkey::unit_rows(rows, &run.units);
    let got = passkey::recordable(
        &run.record,
        &passkey::Outcome {
            exit: if passed { 0 } else { 1 },
            ok_exits,
            rows: &by_unit,
        },
    );
    got.into_iter()
        .filter_map(|(u, n)| run.keys.get(&u).map(|k| (u, k.clone(), n)))
        .collect()
}

/// A result's `rows` (`{name, verdict}` objects) as rows.
pub fn rows_of(result: &serde_json::Value) -> Vec<Row> {
    result["rows"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| {
                    let name = r["name"].as_str()?;
                    // a verdict is a pass or a skip only when it says so: `crash` and anything unknown fail the row,
                    // so a unit with such a row is never recorded
                    let (verdict, class) = match r["verdict"].as_str()? {
                        "pass" => (RowVerdict::Pass, None),
                        "skip" => (RowVerdict::Skip, None),
                        "crash" => (RowVerdict::Fail, Some(forseti::RowClass::Crash)),
                        _ => (RowVerdict::Fail, None),
                    };
                    Some(Row {
                        name: name.to_string(),
                        verdict,
                        class,
                        missing: vec![],
                        excerpt: None,
                        classname: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    mod rk;

    const METADATA: &str = "hub-core crates/hub/core\n\
        hub-wire crates/hub/wire hub-core\n\
        ui-kit crates/ui/kit\n\
        app app hub-wire ui-kit\n";

    /// A stage's identity with no claims.
    fn sid(stage: &str) -> StageId {
        StageId {
            stage: stage.into(),
            key: KeyCfg {
                lists: true,
                ..KeyCfg::default()
            },
            ..StageId::default()
        }
    }

    fn cache(files: Vec<TreeFile>, filtered: bool) -> UnitCache {
        UnitCache {
            list: vec!["units".into()],
            reader: "lines".into(),
            dialect: Some("args:--package={name}".into()),
            select_all: false,
            template: vec!["cargo".into(), "nextest".into(), "run".into(), ROWS.into()],
            filtered,
            files: Some(Arc::new(files)),
            ..UnitCache::default()
        }
    }

    fn tree() -> Vec<TreeFile> {
        let units = read_units("lines", METADATA).unwrap();
        units
            .iter()
            .map(|u| {
                TreeFile::new(
                    format!("{}/src/lib.rs", u.dir),
                    0o100644,
                    format!("b-{}", u.name),
                )
            })
            .collect()
    }

    /// [D] a unit with a record is left out of the command; the rest run, selected by package.
    #[test]
    fn only_the_units_without_a_record_run() {
        let files = tree();
        let uc = cache(files, false);
        let units = read_units("lines", METADATA).unwrap();
        let keys = uc.keys(&sid("nextest"), &units).unwrap();
        let first = &units[0].name;
        let have = |u: &str, k: &str| {
            (u == first && keys.get(u).map(String::as_str) == Some(k)).then_some(5)
        };
        let a = answer(&uc, &sid("nextest"), METADATA, false, 10, &have);
        let argv = a.argv.unwrap();
        assert_eq!(&argv[..3], &["cargo", "nextest", "run"]);
        assert!(argv[3..].iter().all(|a| a.starts_with("--package=")));
        assert!(!argv.contains(&format!("--package={first}")));
        assert!(argv.len() > 3);
        let run = a.run.unwrap();
        assert_eq!(run.cached, vec![first.clone()]);
        assert!(!run.record.contains(first));
    }

    /// [D] every unit recorded: the job is a no-op; none recorded: everything runs; `fresh` runs and records all.
    #[test]
    fn a_fully_recorded_stage_runs_nothing_and_fresh_runs_everything() {
        let uc = cache(tree(), false);
        let all = |_: &str, _: &str| Some(1);
        let id = sid("nextest");
        let a = answer(&uc, &id, METADATA, false, 10, &all);
        assert!(a.skip && a.argv.is_none());
        assert!(a.run.unwrap().record.is_empty());
        let none = |_: &str, _: &str| None;
        let b = answer(&uc, &id, METADATA, false, 10, &none);
        assert!(b.argv.unwrap().iter().any(|a| a.starts_with("--package=")));
        let f = answer(&uc, &id, METADATA, true, 10, &all);
        let run = f.run.unwrap();
        assert_eq!(run.record.len(), run.units.len());
        // whole: no selector, the `{rows}` item gone
        assert_eq!(
            f.argv,
            Some(vec!["cargo".into(), "nextest".into(), "run".into()])
        );
    }

    /// [D] a filtered stage, an unreadable listing and a lost tree answer none: the job runs as it is.
    #[test]
    fn what_cannot_be_keyed_runs_whole_and_records_nothing() {
        let none = |_: &str, _: &str| None;
        let id = sid("nextest");
        assert_eq!(
            answer(&cache(tree(), true), &id, METADATA, false, 1, &none),
            Answer::off()
        );
        assert_eq!(
            answer(&cache(tree(), false), &id, "oneword", false, 1, &none),
            Answer::off()
        );
        let mut lost = cache(tree(), false);
        lost.files = None;
        assert_eq!(answer(&lost, &id, METADATA, false, 1, &none), Answer::off());
    }

    /// [D] pure (Review 22 second pass, blocker): a `crash` row, or one with a verdict nobody knows, fails its row, so
    /// its unit is not recorded, even in a job that ended red with the other rows passing
    #[test]
    fn a_crashed_row_keeps_its_unit_unrecorded() {
        let uc = cache(tree(), false);
        let none = |_: &str, _: &str| None;
        let run = answer(&uc, &sid("nextest"), METADATA, false, 1, &none)
            .run
            .unwrap();
        let (a, b) = (run.units[0].name.clone(), run.units[1].name.clone());
        let result = serde_json::json!({"rows": [
            {"name": format!("{a}::t"), "verdict": "pass"},
            {"name": format!("{b}::t"), "verdict": "pass"},
            {"name": format!("{b}::segv"), "verdict": "crash"},
            {"name": format!("{a}::s"), "verdict": "skip"},
        ]});
        let rows = rows_of(&result);
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows.iter()
                .filter(|r| r.verdict == RowVerdict::Fail)
                .count(),
            1
        );
        let got = recordable(&run, &rows, false, &[]);
        assert!(got.iter().any(|(u, _, _)| *u == a), "{got:?}");
        assert!(!got.iter().any(|(u, _, _)| *u == b), "{got:?}");
        let odd = serde_json::json!({"rows": [{"name": format!("{a}::t"), "verdict": "weird"}]});
        assert_eq!(rows_of(&odd)[0].verdict, RowVerdict::Fail);
    }

    /// [D] pure: a gate stage's `max-age` makes a unit record that is older than it missing, so the unit runs again; with
    /// no `max-age` a record of any age counts
    #[test]
    fn a_gate_max_age_makes_an_old_unit_record_missing() {
        let mut uc = cache(tree(), false);
        uc.max_age = Some(100);
        let id = sid("nextest");
        let now = 1000;
        let record_at = |at: u64| move |_: &str, _: &str| Some(at);
        assert!(answer(&uc, &id, METADATA, false, now, &record_at(now - 50)).skip);
        let stale = answer(&uc, &id, METADATA, false, now, &record_at(now - 101));
        assert!(!stale.skip, "an old record is missing");
        let run = stale.run.unwrap();
        assert_eq!(run.record.len(), run.units.len(), "every unit runs again");
        uc.max_age = None;
        assert!(answer(&uc, &id, METADATA, false, now, &record_at(1)).skip);
    }

    /// [D] a pass records every unit it ran; a red run only the units whose rows all passed.
    #[test]
    fn a_pass_records_the_units_it_ran() {
        let uc = cache(tree(), false);
        let none = |_: &str, _: &str| None;
        let run = answer(&uc, &sid("nextest"), METADATA, false, 1, &none)
            .run
            .unwrap();
        let a = run.units[0].name.clone();
        let rows = vec![Row::pass(&format!("{a}::t"))];
        let got = recordable(&run, &rows, true, &[]);
        assert_eq!(got.len(), run.units.len());
        let red = vec![
            Row::pass(&format!("{a}::t")),
            Row::fail(
                &format!("{}::u", run.units[1].name),
                forseti::RowClass::Assert,
            ),
        ];
        let got = recordable(&run, &red, false, &[]);
        assert!(got.iter().any(|(u, _, n)| *u == a && *n == 1));
        assert!(!got.iter().any(|(u, _, _)| *u == run.units[1].name));
    }
}
