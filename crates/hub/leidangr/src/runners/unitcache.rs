//! A stage's pass records on the hub's side of a runner's job (`docs/develop/testing.md`, "Pass records for job packs"). The runner
//! lists the stage's units inside the job's own container (`units-ask`) and sends the listing back (`units`); the hub
//! keys every unit ([`forseti::passkey`]), asks its records, and answers with the command to run in place of the
//! job's own (`units-plan`): the units without a record, or a no-op when every unit has one. At the job's end the
//! passed units are recorded. Pure: the queue holds the state and the store.
//!
//! A job the cache cannot serve (no listing, a reader that fails, a restarted hub that lost the frozen tree's files)
//! answers `none`: the runner runs the job whole and nothing is recorded.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use forseti::dialect;
use forseti::passkey::{self, Extras, Hits, Plan, PlanIn, TreeFile, UnitDef};
use forseti::stage::{KeyCfg, StageId};
use forseti::unitkey::{self, KeyParts, UnitView, Unkeyed};
use forseti::{Canon, Row, RowVerdict};
use serde::{Deserialize, Serialize};
use sleipnir::proto::ProgramDigest;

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
    /// The stage's claim (`keep-going = true`) that its command runs every test also after a failure.
    #[serde(default)]
    pub keep_going: bool,
    pub max_age: Option<u64>,
    /// The job's command with `{rows}` kept where a selection goes.
    pub template: Vec<String>,
    /// The check asked for rows (`STAGE=A,B`): the stage never skips or records.
    pub filtered: bool,
    /// A gate stage: when its whole-tree record (a stage with `key-paths`) is missing, every unit runs and is recorded,
    /// so the record `jobs green` asks for gets written.
    #[serde(default)]
    pub whole_if_missing: bool,
    /// An output-keyed stage: what the runner is told (`units-ask`). None for a declared or traced stage.
    #[serde(default)]
    pub output: Option<sleipnir::proto::OutputSpec>,
    /// The tree the keys are of (the frozen tree's key): what the unit list is stored under.
    pub tree_key: String,
    /// The files (path, mode, git blob id) of the frozen tree's files, for the keys; not in the job's row (the store's `job_units`).
    #[serde(skip)]
    pub files: Option<Arc<Vec<TreeFile>>>,
}

/// What a listed stage ran, kept until its job ends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub units: Vec<UnitDef>,
    /// The key a pass of each unit is recorded at: the declared key, or for an output-keyed stage the output key.
    pub keys: BTreeMap<String, String>,
    /// An output-keyed stage: the tree key of every unit (level 1). A unit that passes also records a row at this key.
    pub tree_keys: BTreeMap<String, String>,
    /// An output-keyed stage: the parts of each unit's output key, kept for `jobs why`.
    pub parts: BTreeMap<String, KeyParts>,
    /// An output-keyed stage: the units that had a record at their output key. They do not run; their tree row is written
    /// at the job's end.
    pub tree_only: Vec<String>,
    /// An output-keyed stage: why a unit has no output key (no row of any kind is written for it).
    pub no_key: Vec<(String, Unkeyed)>,
    /// The units a pass records.
    pub record: Vec<String>,
    /// The units that had a record (the stage's `cached` count).
    pub cached: Vec<String>,
    /// The whole-tree key of a stage with `key-paths` ([`whole_key`]); none for any other.
    pub whole: Option<String>,
    /// A traced stage: the fixed part the lookup used (every unit's key is this one value); none: none was made.
    pub fixed: Option<String>,
    /// [`UnitCache::keep_going`]: whether a red run may record the units that passed.
    pub keep_going: bool,
}

/// The hub's answer to `units`: the command to run (none: the job as it is) and what to keep for the job's end.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub argv: Option<Vec<String>>,
    /// Every unit has a record (these): nothing runs, and the attempt passes without its row expectations. None: it runs.
    pub skip: Option<Hits>,
    /// An output-keyed stage's level 1 missed: the runner builds first and answers `units` again.
    pub then_build: bool,
    /// The resolved view of each unit that runs (an output-keyed stage's level 2).
    pub views: Vec<UnitView>,
    pub run: Option<Run>,
    /// Why the run records nothing: said in the job's log, the hub's log and `jobs why`. None: it may record.
    pub off: Option<Unkeyed>,
}

impl Answer {
    /// The job runs as it is and records nothing, because of WHY.
    pub(super) fn off(why: Unkeyed) -> Answer {
        Answer {
            off: Some(why),
            ..Answer::default()
        }
    }
}

/// Why the stage ID has no key at the runner's key facts FACTS: the facts it names that the runner does not say (none of
/// them known: no names).
fn facts_unknown(id: &StageId, facts: Option<&BTreeMap<String, String>>) -> Unkeyed {
    let named = id.output.as_ref().map(|o| o.facts.as_slice());
    Unkeyed::FactsUnknown(match facts {
        None => vec![],
        Some(known) => named
            .unwrap_or_default()
            .iter()
            .map(|f| f.word().to_string())
            .filter(|w| !known.contains_key(w))
            .collect(),
    })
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
    /// stage's command with `{rows}` kept; KEEP_GOING the stage's claim as `ResolvedStage` has it; FILES the frozen
    /// tree's listing under TREE_KEY. The key material is the stage's identity's ([`key_cfg`]), not kept here.
    pub fn of(
        canon: &Canon,
        template: &[String],
        keep_going: bool,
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
        Some(UnitCache {
            list,
            reader,
            dialect,
            select_all: str_of("split-select").as_deref() == Some("all"),
            keep_going,
            max_age: None,
            template: template.to_vec(),
            filtered,
            whole_if_missing: false,
            output: None,
            tree_key: tree_key.to_string(),
            files: Some(files),
        })
    }

    /// Whether the stage's command can be limited to some units: it has a dialect, and a `{rows}` for the dialect's words.
    fn selects(&self) -> bool {
        self.dialect.is_some() && self.template.iter().any(|a| a == ROWS)
    }

    /// The key of every unit of UNITS at this tree, by the stage's identity ID.
    pub fn keys(&self, id: &StageId, units: &[UnitDef]) -> Option<BTreeMap<String, String>> {
        let files = self.files.as_ref()?;
        Some(metered(|steps| id.unit_keys_steps(units, files, steps)))
    }

    /// The key of the stage's whole-tree record (a stage with `key-paths` only): every input of the stage, claimed or
    /// not, as the key of a stage with one unit. A full run that records every unit writes it too.
    pub fn whole_key(&self, id: &StageId) -> Option<String> {
        if id.key.extras.key_paths.is_empty() {
            return None;
        }
        let files = self.files.as_ref()?;
        metered(|steps| id.unit_key_steps(passkey::PROJECT, &[], files, steps))
    }

    /// The keys `jobs green` asks for ([`StageId::gate_keys`]).
    pub fn gate_keys(&self, id: &StageId, units: &[UnitDef]) -> Option<BTreeMap<String, String>> {
        let files = self.files.as_ref()?;
        Some(metered(|steps| id.gate_keys_steps(units, files, steps)))
    }
}

/// F, a key's walk, and the steps it took given to the control plane's work meter (prevention D, the scale check):
/// forseti only counts them (it has no threads), so the hub's turn that keys a tree is charged the walk's own work.
pub(crate) fn metered<T>(f: impl FnOnce(&mut passkey::Steps) -> T) -> T {
    let mut steps = passkey::Steps::default();
    let out = f(&mut steps);
    saman::plane::spend(steps.0);
    out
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
            whole_tree: canon.get("key-whole-tree").map(strs).unwrap_or_default(),
            global_dirs: canon.get("key-global-dirs").map(strs).unwrap_or_default(),
            files: extra_files(canon),
            key_paths: match canon.get("key-paths") {
                Some(Canon::Plist(kv)) => kv.iter().map(|(u, v)| (u.clone(), strs(v))).collect(),
                _ => vec![],
            },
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
    let q = Ask {
        fresh,
        now,
        have,
        facts,
        beside: None,
    };
    answer_declared(uc, id, text, &q)
}

/// The answer to a listing TEXT of a stage whose keys are not output keys, from what Q reads.
fn answer_declared(uc: &UnitCache, id: &StageId, text: &str, q: &Ask<'_>) -> Answer {
    if uc.filtered {
        return Answer::off(Unkeyed::Filtered);
    }
    match read_units(&uc.reader, text) {
        Ok(units) => answer_keyed(uc, id, units, q, None),
        Err(e) => Answer::off(Unkeyed::UnitsUnknown(e.to_string())),
    }
}

/// The unit that runs beside the chosen ones, from the keys of every unit (`job::passes::beside_in`).
pub type Beside<'a> = dyn Fn(&[String], &BTreeMap<String, String>) -> Option<String> + 'a;

/// What a lookup reads: `--fresh`, the time, the record of a unit at a key (HAVE), the runner's key facts, and the unit
/// that a part run needs beside its own (BESIDE; none: nothing says that the chosen units may have no tests).
#[derive(Clone, Copy)]
pub struct Ask<'a> {
    pub fresh: bool,
    pub now: u64,
    pub have: &'a dyn Fn(&str, &str) -> Option<u64>,
    pub facts: Option<&'a BTreeMap<String, String>>,
    pub beside: Option<&'a Beside<'a>>,
}

/// Why a stage whose listing names no unit runs whole and records nothing.
fn no_units() -> Unkeyed {
    Unkeyed::UnitsUnknown("the listing names no unit".into())
}

/// [`answer_at`] over the listed UNITS, with the keys of the units given by the caller (an output-keyed stage's tree keys,
/// for a runner that makes no views: it works as a declared stage over those keys).
fn answer_keyed(
    uc: &UnitCache,
    id: &StageId,
    units: Vec<UnitDef>,
    q: &Ask<'_>,
    given: Option<BTreeMap<String, String>>,
) -> Answer {
    let Ask {
        fresh,
        now,
        have,
        facts,
        beside,
    } = *q;
    let traced = id.recorded.is_some();
    let fixed = facts.and_then(|f| id.fixed_part(f));
    let keys = if let Some(given) = given {
        given
    } else if traced {
        units
            .iter()
            .map(|u| (u.name.clone(), fixed.clone().unwrap_or_default()))
            .collect()
    } else {
        let Some(keys) = uc.keys(id, &units) else {
            return Answer::off(Unkeyed::TreeUnknown);
        };
        keys
    };
    let none = |_: &str, _: &str| None;
    let have: &dyn Fn(&str, &str) -> Option<u64> = if traced && fixed.is_none() {
        &none
    } else {
        have
    };
    // a gate stage whose whole-tree record is missing, or older than the stage's max-age, runs whole, whatever its
    // units have
    let whole_missing = uc.whole_if_missing
        && uc.whole_key(id).is_some_and(|k| {
            have(passkey::PROJECT, &k).is_none_or(|at| !passkey::fresh_enough(at, now, uc.max_age))
        });
    let fresh = fresh || whole_missing;
    let plan = passkey::plan(&PlanIn {
        keys: Some(&keys),
        fresh,
        filtered: false,
        max_age: if traced { None } else { uc.max_age },
        now,
        has_dialect: uc.selects(),
        select_all: uc.select_all,
        have,
    });
    let hit = |u: &str| keys.get(u).is_some_and(|k| have(u, k).is_some());
    let (argv, record) = match plan {
        Plan::Off => return Answer::off(Unkeyed::TreeUnknown),
        Plan::NoUnits => return Answer::off(no_units()),
        // nothing runs: the attempt passes as it is
        Plan::Cached(hits) => {
            let cached = units.iter().map(|u| u.name.clone()).collect();
            return Answer {
                argv: None,
                skip: Some(hits),
                run: Some(Run {
                    units,
                    keys,
                    record: vec![],
                    cached,
                    whole: uc.whole_key(id),
                    fixed: fixed.clone(),
                    ..Run::default()
                }),
                ..Answer::default()
            };
        }
        Plan::Run {
            select: None,
            record,
        } => (whole(&uc.template), record),
        Plan::Run {
            select: Some(mut chosen),
            record,
        } => {
            // units that had no test may still have none: one with tests runs beside them, and it is not recorded
            let more = beside.and_then(|b| b(&chosen, &keys));
            chosen.extend(more);
            let Some(out) = selected(uc, &units, &chosen) else {
                return Answer::off(Unkeyed::NoSelector);
            };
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
        run: Some(Run {
            units,
            keys,
            record,
            cached,
            whole: uc.whole_key(id),
            fixed,
            ..Run::default()
        }),
        ..Answer::default()
    }
}

/// The job's command for the units CHOSEN: its template with `{rows}` replaced by the dialect's selector of those units.
/// None: the stage has no dialect, or its template has no `{rows}`.
fn selected(uc: &UnitCache, units: &[UnitDef], chosen: &[String]) -> Option<Vec<String>> {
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
        return None;
    };
    let mut out = vec![];
    for a in &uc.template {
        if a == ROWS {
            out.extend(items.iter().cloned());
        } else {
            out.push(a.clone());
        }
    }
    Some(out)
}

/// The unit NAME and every unit it uses, directly or not.
fn closure(units: &[UnitDef], name: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut todo = vec![name.to_string()];
    while let Some(n) = todo.pop() {
        if !seen.insert(n.clone()) {
            continue;
        }
        if let Some(u) = units.iter().find(|u| u.name == n) {
            todo.extend(u.deps.iter().cloned());
        }
    }
    seen
}

/// Level 1 of an output-keyed stage: the answer to a runner's listing TEXT. Every unit has a record at its tree key: the
/// attempt passes with no build. Else the runner builds first (`then_build`) and answers `units` again; a runner that
/// makes no views gets level 1 only and runs as a declared stage over the tree keys (M5). A filtered run looks nothing up:
/// it builds, and [`answer_built`] gives it the views alone. A stage that is not output-keyed has [`answer_declared`]'s
/// answer.
pub fn answer_listed(uc: &UnitCache, id: &StageId, text: &str, q: &Ask<'_>) -> Answer {
    if id.output.is_none() {
        return answer_declared(uc, id, text, q);
    }
    let units = match read_units(&uc.reader, text) {
        Ok(units) => units,
        Err(e) => return Answer::off(Unkeyed::UnitsUnknown(e.to_string())),
    };
    let hooked = uc
        .output
        .as_ref()
        .is_some_and(|o| o.view_hook_env.is_some());
    if uc.filtered {
        // the tests run in their views as in a full run; a runner that makes none runs them as they are
        return Answer {
            then_build: hooked && q.facts.is_some_and(unitkey::can_view),
            run: Some(Run {
                units,
                ..Run::default()
            }),
            ..Answer::off(Unkeyed::Filtered)
        };
    }
    let (Some(facts), Some(fixed)) = (q.facts, q.facts.and_then(|f| id.fixed_part(f))) else {
        return Answer::off(facts_unknown(id, q.facts));
    };
    // the preset names no hook for this runner's architecture: no process would get a view
    if unitkey::can_view(facts) && !hooked {
        return Answer::off(Unkeyed::ViewUnavailable);
    }
    let scheme = unitkey::scheme_of(facts);
    let tree_keys: BTreeMap<String, String> = units
        .iter()
        .map(|u| {
            (
                u.name.clone(),
                unitkey::tree_key(&scheme, &fixed, &uc.tree_key, &u.name),
            )
        })
        .collect();
    if !unitkey::can_view(facts) {
        return answer_keyed(uc, id, units, q, Some(tree_keys));
    }
    let plan = passkey::plan(&PlanIn {
        keys: Some(&tree_keys),
        fresh: q.fresh,
        filtered: false,
        max_age: uc.max_age,
        now: q.now,
        has_dialect: uc.selects(),
        select_all: uc.select_all,
        have: q.have,
    });
    let have = q.have;
    let cached_of = |record: &[String]| -> Vec<String> {
        if q.fresh {
            return vec![];
        }
        units
            .iter()
            .map(|u| u.name.clone())
            .filter(|u| {
                !record.contains(u) && tree_keys.get(u).is_some_and(|k| have(u, k).is_some())
            })
            .collect()
    };
    match plan {
        Plan::Off => Answer::off(Unkeyed::TreeUnknown),
        Plan::NoUnits => Answer::off(no_units()),
        // nothing runs and nothing is built: every row is there already
        Plan::Cached(hits) => {
            let cached = cached_of(&[]);
            Answer {
                skip: Some(hits),
                run: Some(Run {
                    units,
                    cached,
                    tree_keys,
                    ..Run::default()
                }),
                ..Answer::default()
            }
        }
        Plan::Run { record, .. } => {
            let cached = cached_of(&record);
            Answer {
                then_build: true,
                run: Some(Run {
                    units,
                    record,
                    cached,
                    tree_keys,
                    ..Run::default()
                }),
                ..Answer::default()
            }
        }
    }
}

/// What the runner's second `units` says: the programs it hashed, the units it could not make keys for, and why it
/// failed as a whole (the executables command or the hashing).
pub struct Built<'a> {
    pub programs: &'a [ProgramDigest],
    pub no_key: &'a [(String, Unkeyed)],
    pub err: Option<&'a str>,
}

/// Level 2 of an output-keyed stage: HELD is what level 1 kept (its units, the units that missed at their tree keys in
/// `record`, the tree keys), BUILT what the build made. Each unit that missed gets its view and its output key; one with
/// a record at that key does not run (its tree row is written at the job's end). The rest run with the resolved views.
/// A unit that cannot be keyed has a typed reason, runs, and is recorded under no key; when such a unit runs, no view is
/// made at all (a program outside the table would be refused) and the job runs as it is. A filtered run is the job's own
/// command (its rows are the filter's) in the view of every unit: no key, no skip and no record.
pub fn answer_built(
    uc: &UnitCache,
    id: &StageId,
    held: &Run,
    built: &Built<'_>,
    q: &Ask<'_>,
) -> Answer {
    let (Some(cfg), Some(files)) = (id.output.as_deref(), uc.files.as_deref()) else {
        return Answer::off(Unkeyed::TreeUnknown);
    };
    let (facts, fixed) = match (q.facts, q.facts.and_then(|f| id.fixed_part(f))) {
        (Some(facts), Some(fixed)) => (facts, fixed),
        // a filtered run has no key, so it needs no fact
        (Some(facts), None) if uc.filtered => (facts, String::new()),
        _ => return Answer::off(facts_unknown(id, q.facts)),
    };
    let scheme = unitkey::scheme_of(facts);
    let units = &held.units;
    let candidates = &held.record;
    let mut no_key: Vec<(String, Unkeyed)> = vec![];
    let mut programs = unitkey::UnitPrograms::default();
    if let Some(e) = built.err {
        for u in candidates {
            no_key.push((u.clone(), Unkeyed::ProgramsUnknown(e.to_string())));
        }
    } else {
        for p in built.programs {
            programs
                .by_unit
                .entry(p.unit.clone())
                .or_default()
                .push(unitkey::Program {
                    kind: p.kind,
                    path: p.path.clone(),
                    sha256: p.sha256.clone(),
                });
        }
        for (u, why) in built.no_key {
            no_key.push((u.clone(), why.clone()));
        }
    }
    let out_digests: Vec<(String, String)> = built
        .programs
        .iter()
        .map(|p| (p.path.clone(), p.sha256.clone()))
        .collect();
    let mut views: BTreeMap<String, UnitView> = BTreeMap::new();
    let mut parts: BTreeMap<String, KeyParts> = BTreeMap::new();
    // every unit has a view (a job that runs whole shows each unit's programs to the wrapper); the units that missed at
    // their tree keys have a key as well
    for def in units {
        let name = &def.name;
        let wants_key = candidates.contains(name);
        // a view that lacks a program of the unit would refuse that program
        if built.err.is_some() || no_key.iter().any(|(u, _)| u == name) {
            continue;
        }
        let mut extra = cfg.extra_all.clone();
        for (u, e) in &cfg.extra {
            if u == name {
                extra.extend(e.iter().cloned());
            }
        }
        let spec = unitkey::ViewSpec {
            unit: name.clone(),
            folder: def.dir.clone(),
            extra,
            git: cfg.git.contains(name),
            stage_files: cfg.stage_files.clone(),
        };
        let view = unitkey::resolve_view(&spec, &programs, &closure(units, name));
        if !wants_key {
            views.insert(name.clone(), view);
            continue;
        }
        match unitkey::output_key(&scheme, &fixed, &view, files, &out_digests, None) {
            Some(p) => {
                parts.insert(name.clone(), p);
                views.insert(name.clone(), view);
            }
            None => no_key.push((
                name.clone(),
                Unkeyed::ProgramUnknown(format!(
                    "the view of `{name}` has an entry with no digest, or it needs the commit id"
                )),
            )),
        }
    }
    if uc.filtered {
        let all = units.iter().all(|u| views.contains_key(&u.name));
        return Answer {
            views: units
                .iter()
                .filter_map(|u| views.remove(&u.name))
                .filter(|_| all)
                .collect(),
            run: Some(Run {
                units: units.clone(),
                no_key,
                ..Run::default()
            }),
            ..Answer::off(Unkeyed::Filtered)
        };
    }
    let keys: BTreeMap<String, String> = parts
        .iter()
        .map(|(u, p)| (u.clone(), p.key.clone()))
        .collect();
    let have = q.have;
    let hit = |u: &String| {
        !q.fresh
            && keys.get(u).is_some_and(|k| {
                have(u, k).is_some_and(|at| passkey::fresh_enough(at, q.now, uc.max_age))
            })
    };
    let to_run: Vec<String> = candidates.iter().filter(|u| !hit(u)).cloned().collect();
    let tree_only: Vec<String> = candidates.iter().filter(|u| hit(u)).cloned().collect();
    // the units a pass records: the keyed ones that run
    let record: Vec<String> = to_run
        .iter()
        .filter(|u| keys.contains_key(*u))
        .cloned()
        .collect();
    let base = Run {
        units: units.clone(),
        keys: keys.clone(),
        tree_keys: held.tree_keys.clone(),
        parts: parts.clone(),
        tree_only: tree_only.clone(),
        no_key: no_key.clone(),
        record: record.clone(),
        cached: tree_only.clone(),
        ..Run::default()
    };
    if to_run.is_empty() {
        // each unit that missed at its tree key has a record at its output key (a level 2 is asked only for such units)
        let hits = keys
            .iter()
            .filter(|(u, _)| tree_only.contains(u))
            .map(|(u, k)| (u.clone(), k.clone()))
            .collect();
        let Some(hits) = Hits::of(hits) else {
            return Answer::off(no_units());
        };
        return Answer {
            skip: Some(hits),
            run: Some(base),
            ..Answer::default()
        };
    }
    let selecting = uc.selects() && !uc.select_all;
    let chosen = if selecting {
        to_run.clone()
    } else {
        units.iter().map(|u| u.name.clone()).collect()
    };
    let argv = if selecting {
        selected(uc, units, &to_run)
    } else {
        Some(whole(&uc.template))
    };
    let Some(argv) = argv else {
        return Answer::off(Unkeyed::NoSelector);
    };
    // every process of a unit that runs needs its view: one unit with no key and a run means no view for any
    let unkeyed_runs = chosen.iter().any(|u| !views.contains_key(u));
    if unkeyed_runs {
        return Answer {
            argv: Some(argv),
            off: no_key.first().map(|(_, why)| why.clone()),
            run: Some(Run {
                keys: BTreeMap::new(),
                record: vec![],
                parts: BTreeMap::new(),
                tree_only: vec![],
                tree_keys: BTreeMap::new(),
                ..base
            }),
            ..Answer::default()
        };
    }
    Answer {
        argv: Some(argv),
        views: chosen
            .iter()
            .filter_map(|u| views.get(u).cloned())
            .collect(),
        run: Some(base),
        ..Answer::default()
    }
}

/// The units whose view could not be made, from the `view_failures` of an attempt's RESULT (the runner read the records
/// that its wrapper left, one for each unit): `ViewFailed("STEP: ERROR")` for each unit.
pub fn view_failures(result: &serde_json::Value) -> BTreeMap<String, Unkeyed> {
    let Some(list) = result["view_failures"].as_array() else {
        return BTreeMap::new();
    };
    list.iter()
        .filter_map(|f| {
            let unit = f["unit"].as_str()?;
            let (step, error) = (f["step"].as_str()?, f["error"].as_str()?);
            Some((
                unit.to_string(),
                Unkeyed::ViewFailed(format!("{step}: {error}")),
            ))
        })
        .collect()
}

/// The suites (the text before the first `::` of a row's name) of ROWS that no unit of RUN's listing owns
/// ([`passkey::unit_of`]: the one unit of a project of one owns them all), sorted. None for a stage that lists no units; a
/// row that names no suite says nothing.
pub fn unlisted(run: &Run, rows: &[Row]) -> Vec<String> {
    if run.units.is_empty() {
        return vec![];
    }
    let suites: BTreeSet<&str> = rows
        .iter()
        .filter(|r| passkey::unit_of(&r.name, &run.units).is_none())
        .filter_map(|r| Some(r.name.split_once("::")?.0))
        .collect();
    suites.into_iter().map(String::from).collect()
}

/// The units RUN records for a job that ended as PASSED, from its ROWS: each unit's key and test count. A report with a
/// suite that no unit owns ([`unlisted`]) records nothing: the listing is short, so what its keys cover is not known. A red
/// run records nothing unless its stage keeps going: a unit with passed rows alone may have tests that never started.
pub fn recordable(run: &Run, rows: &[Row], passed: bool) -> Vec<(String, String, u32)> {
    if !unlisted(run, rows).is_empty() || !(passed || run.keep_going) {
        return vec![];
    }
    // a red row that names no suite may be no listed unit's: no unit would run again for it, so none is recorded
    let lost =
        |r: &Row| r.verdict == RowVerdict::Fail && passkey::unit_of(&r.name, &run.units).is_none();
    if !passed && rows.iter().any(lost) {
        return vec![];
    }
    let by_unit = passkey::unit_rows(rows, &run.units);
    let got = passkey::recordable(
        &run.record,
        &passkey::Outcome {
            passed,
            rows: &by_unit,
        },
    );
    // a listing of one unit has the project's one key: its record holds every test of the report
    let count = |unit: &str, n: u32| match unit {
        passkey::PROJECT => by_unit.iter().map(|u| u.passed).sum::<u32>(),
        _ => n,
    };
    let mut out: Vec<(String, String, u32)> = got
        .into_iter()
        .filter_map(|(u, n)| {
            let k = run.keys.get(&u)?.clone();
            let n = count(&u, n);
            Some((u, k, n))
        })
        .collect();
    // a run that recorded every unit also records the whole tree, which `jobs green` asks for
    if let Some(whole) = &run.whole
        && passed
        && run.record.len() == run.units.len()
        && out.len() == run.units.len()
    {
        let tests = out.iter().map(|(_, _, n)| *n).sum();
        out.push((passkey::PROJECT.to_string(), whole.clone(), tests));
    }
    out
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

    mod ok;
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

    /// The identity of a stage whose `key-paths` give `hub-core` the claim `docs/hub-core/`.
    fn claiming(stage: &str) -> StageId {
        let mut id = sid(stage);
        id.key.extras.key_paths = vec![("hub-core".into(), vec!["docs/hub-core/".into()])];
        id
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
        assert!(a.skip.is_some() && a.argv.is_none());
        assert!(a.run.unwrap().record.is_empty());
        let none = |_: &str, _: &str| None;
        let b = answer(&uc, &id, METADATA, false, 10, &none);
        let run = b.run.unwrap();
        assert_eq!(run.record.len(), run.units.len());
        assert_eq!(b.argv, Some(strs(&["cargo", "nextest", "run"])), "whole");
        let f = answer(&uc, &id, METADATA, true, 10, &all);
        let run = f.run.unwrap();
        assert_eq!(run.record.len(), run.units.len());
        // whole: no selector, the `{rows}` item gone
        assert_eq!(
            f.argv,
            Some(vec!["cargo".into(), "nextest".into(), "run".into()])
        );
    }

    /// [D] a filtered stage, an unreadable listing and a lost tree answer only why: the job runs as it is.
    #[test]
    fn what_cannot_be_keyed_runs_whole_and_records_nothing() {
        let none = |_: &str, _: &str| None;
        let id = sid("nextest");
        assert_eq!(
            answer(&cache(tree(), true), &id, METADATA, false, 1, &none),
            Answer::off(Unkeyed::Filtered)
        );
        let unread = answer(&cache(tree(), false), &id, "oneword", false, 1, &none);
        let Some(why @ Unkeyed::UnitsUnknown(_)) = unread.off.clone() else {
            panic!("{unread:?}");
        };
        assert_eq!(unread, Answer::off(why));
        let mut lost = cache(tree(), false);
        lost.files = None;
        assert_eq!(
            answer(&lost, &id, METADATA, false, 1, &none),
            Answer::off(Unkeyed::TreeUnknown)
        );
    }

    fn strs(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn passes(names: &[&str]) -> Vec<Row> {
        rows_of(&serde_json::json!({
            "rows": names
                .iter()
                .map(|n| serde_json::json!({"name": n, "verdict": "pass"}))
                .collect::<Vec<_>>()
        }))
    }

    /// [D] pure: a run of every unit has no selection, and the words of the pack's own command stay, a `--filterset` too; a
    /// run that a person filtered keeps the job's own command and records nothing, as before.
    #[test]
    fn a_whole_run_keeps_the_packs_own_filterset_and_a_filtered_run_is_as_it_was() {
        let none = |_: &str, _: &str| None;
        let mut uc = cache(tree(), false);
        uc.template = strs(&[
            "nextest",
            "--filterset=not(test(slow))",
            ROWS,
            "--no-fail-fast",
        ]);
        let a = answer(&uc, &sid("nextest"), METADATA, false, 10, &none);
        assert_eq!(
            a.argv,
            Some(strs(&[
                "nextest",
                "--filterset=not(test(slow))",
                "--no-fail-fast"
            ]))
        );
        // one unit has a record: the selection comes in beside the pack's own filter
        let first = |u: &str, _: &str| (u == "hub-core").then_some(5);
        let argv = answer(&uc, &sid("nextest"), METADATA, false, 10, &first)
            .argv
            .unwrap();
        assert_eq!(argv[1], "--filterset=not(test(slow))");
        assert!(argv.contains(&"--package=app".to_string()), "{argv:?}");
        uc.filtered = true;
        assert_eq!(
            answer(&uc, &sid("nextest"), METADATA, false, 10, &none),
            Answer::off(Unkeyed::Filtered)
        );
    }

    /// The listing that lost the unit `n`, whose folder is in the folder of `outer`, and the files of the tree: N's program
    /// has the content BLOB.
    fn lost_n(blob: &str) -> (&'static str, UnitCache) {
        let files = vec![
            TreeFile::new("crates/outer/src/lib.rs", 0o100644, "o1"),
            TreeFile::new("crates/outer/n/src/lib.rs", 0o100644, blob),
            TreeFile::new("crates/other/src/lib.rs", 0o100644, "x1"),
        ];
        (
            "outer crates/outer\nother crates/other\n",
            cache(files, false),
        )
    }

    /// [D] pure (a listing that lost a unit and stays short): the first run is whole, so its report has the tests of the lost
    /// unit `n`, and it records nothing. The next run finds no record and is whole again: a later change in `n` is always
    /// tested.
    #[test]
    fn a_short_listing_that_stays_short_records_nothing_so_each_run_is_whole() {
        let (short, uc) = lost_n("n1");
        let none = |_: &str, _: &str| None;
        let a = answer(&uc, &sid("nextest"), short, false, 10, &none);
        assert_eq!(a.argv, Some(strs(&["cargo", "nextest", "run"])));
        let run = a.run.unwrap();
        let rows = passes(&["outer::t", "other::t", "n::t", "n::deep::t"]);
        assert_eq!(unlisted(&run, &rows), ["n"]);
        assert_eq!(recordable(&run, &rows, true), vec![]);
        // a red run says nothing of its green units either
        assert_eq!(recordable(&run, &rows, false), vec![]);
        // so nothing has a record when `n` changes, and the run is whole
        let (short, uc) = lost_n("n2");
        let b = answer(&uc, &sid("nextest"), short, false, 20, &none);
        assert!(b.skip.is_none());
        assert_eq!(b.argv, Some(strs(&["cargo", "nextest", "run"])));
    }

    /// [D] pure: the same, and the lost unit has no tests: the report names only listed units, each records, and nothing is
    /// lost, because no test of `n` exists. A test that `n` gets later is in the folder of `outer`: its key moves.
    #[test]
    fn a_lost_unit_with_no_tests_loses_nothing() {
        let (short, uc) = lost_n("n1");
        let none = |_: &str, _: &str| None;
        let run = answer(&uc, &sid("nextest"), short, false, 10, &none)
            .run
            .unwrap();
        let rows = passes(&["outer::t", "other::t"]);
        assert_eq!(unlisted(&run, &rows), Vec::<String>::new());
        let got = recordable(&run, &rows, true);
        assert_eq!(got.len(), 2, "{got:?}");
        let (_, later) = lost_n("n2");
        let units = read_units("lines", short).unwrap();
        let after = later.keys(&sid("nextest"), &units).unwrap();
        assert_ne!(after["outer"], run.keys["outer"]);
    }

    /// [D] pure: the rule judges the names of suites only: a row with no `::`, and the report of a stage of one unit (the
    /// project), name no other unit.
    #[test]
    fn a_report_that_names_no_suite_or_a_project_of_one_unit_has_nothing_unlisted() {
        let (short, uc) = lost_n("n1");
        let none = |_: &str, _: &str| None;
        let run = answer(&uc, &sid("nextest"), short, false, 10, &none)
            .run
            .unwrap();
        assert_eq!(unlisted(&run, &passes(&["plain"])), Vec::<String>::new());
        let run = answer(&uc, &sid("nextest"), "one one\n", false, 10, &none)
            .run
            .unwrap();
        let rows = passes(&["any::t"]);
        assert_eq!(unlisted(&run, &rows), Vec::<String>::new());
        // its record is the project's, whatever the unit is called
        let got = recordable(&run, &rows, true);
        assert!(
            matches!(got.as_slice(), [(u, _, _)] if u == passkey::PROJECT),
            "{got:?}"
        );
    }

    /// [D] pure: a red row that no unit owns leaves a red run with no record, also of a stage that keeps going: no unit would
    /// run again for that row, so the next check would be green over it.
    #[test]
    fn a_red_row_with_no_owner_leaves_no_record() {
        let (short, uc) = lost_n("n1");
        let none = |_: &str, _: &str| None;
        let run = Run {
            keep_going: true,
            ..answer(&uc, &sid("nextest"), short, false, 10, &none)
                .run
                .unwrap()
        };
        let mut rows = passes(&["outer::t", "other::t"]);
        rows.push(Row::fail("plain", forseti::RowClass::Assert));
        assert_eq!(recordable(&run, &rows, false), vec![]);
        // a red row with an owner keeps only its own unit from a record
        rows[2] = Row::fail("other::u", forseti::RowClass::Assert);
        let got = recordable(&run, &rows, false);
        assert!(
            matches!(got.as_slice(), [(u, _, 1)] if u == "outer"),
            "{got:?}"
        );
    }

    /// A cache for a stage with `key-paths` ([`claiming`]).
    fn claimed(files: Vec<TreeFile>) -> UnitCache {
        cache(files, false)
    }

    /// [D] pure (Task 40): `jobs green` asks the stage's whole-tree record, one unit `.`, and never a unit's; a stage
    /// with no `key-paths` is asked per unit as before
    #[test]
    fn green_asks_for_the_whole_record_not_unit_records() {
        let units = read_units("lines", METADATA).unwrap();
        let uc = claimed(tree());
        let id = claiming("conformance");
        let got = uc.gate_keys(&id, &units).unwrap();
        assert_eq!(
            got.keys().collect::<Vec<_>>(),
            [&".".to_string()],
            "{got:?}"
        );
        assert_eq!(
            got.get("."),
            uc.whole_key(&id).as_ref(),
            "the whole-tree key"
        );
        // an edit in a file a unit claims moves the whole key, though it moves only that unit's key
        let mut edited = tree();
        edited.push(TreeFile::new("docs/hub-core/a.md", 0o100644, "b1"));
        let after = claimed(edited);
        assert_ne!(after.whole_key(&id), uc.whole_key(&id));
        let plain = cache(tree(), false);
        assert_eq!(
            plain.gate_keys(&sid("nextest"), &units),
            plain.keys(&sid("nextest"), &units)
        );
        assert!(plain.whole_key(&sid("nextest")).is_none());
    }

    /// [D] pure (prevention D, the scale check): each key the hub makes gives the steps of forseti's walk to the control
    /// plane's work meter, so a turn that keys a tree counts the work of the walk (unit keys, the gate's and the whole
    /// tree's key)
    #[test]
    fn keys_made_on_a_marked_thread_spend_the_steps_of_their_walk() {
        let units = read_units("lines", METADATA).unwrap();
        let plain = cache(tree(), false);
        let plane = saman::plane::enter("runners-queue");
        assert!(plain.keys(&sid("nextest"), &units).is_some());
        let keyed = saman::plane::turn_spent();
        assert!(plain.gate_keys(&sid("nextest"), &units).is_some());
        let gated = saman::plane::turn_spent();
        assert!(
            claimed(tree())
                .whole_key(&claiming("conformance"))
                .is_some()
        );
        let whole = saman::plane::turn_spent();
        drop(plane);
        assert!(
            keyed >= tree().len() as u64
                && gated >= tree().len() as u64
                && whole >= tree().len() as u64,
            "keys {keyed}, gate {gated}, whole {whole}"
        );
    }

    /// [D] pure (Task 40): a pass that records every unit records the whole tree too; a run of some units does not
    #[test]
    fn a_full_run_also_records_the_whole_tree() {
        let uc = claimed(tree());
        let id = claiming("conformance");
        let none = |_: &str, _: &str| None;
        let run = answer(&uc, &id, METADATA, false, 1, &none).run.unwrap();
        assert_eq!(run.whole, uc.whole_key(&id));
        let got = recordable(&run, &[], true);
        let whole = got.iter().find(|(u, _, _)| u == ".").expect("{got:?}");
        assert_eq!(Some(&whole.1), run.whole.as_ref());
        // some units had a record: the run is partial, so no whole-tree record
        let first = run.units[0].name.clone();
        let keys = run.keys.clone();
        let have = |u: &str, k: &str| {
            (u == first && keys.get(u).map(String::as_str) == Some(k)).then_some(5)
        };
        let part = answer(&uc, &id, METADATA, false, 1, &have).run.unwrap();
        assert!(
            !recordable(&part, &[], true)
                .iter()
                .any(|(u, _, _)| u == ".")
        );
        // a stage without `key-paths` never has one
        let plain = answer(
            &cache(tree(), false),
            &sid("nextest"),
            METADATA,
            false,
            1,
            &none,
        )
        .run
        .unwrap();
        assert!(plain.whole.is_none());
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
        let run = Run {
            keep_going: true,
            ..run
        };
        let got = recordable(&run, &rows, false);
        assert!(got.iter().any(|(u, _, _)| *u == a), "{got:?}");
        assert!(!got.iter().any(|(u, _, _)| *u == b), "{got:?}");
        let odd = serde_json::json!({"rows": [{"name": format!("{a}::t"), "verdict": "weird"}]});
        assert_eq!(rows_of(&odd)[0].verdict, RowVerdict::Fail);
    }

    /// [D] pure (Review 22 second pass, should-fix): a gate stage's run with the whole-tree record missing runs every
    /// unit and records them and the whole tree; with the record there it is the partial plan as before
    #[test]
    fn a_gate_run_without_the_whole_record_runs_everything() {
        let mut uc = claimed(tree());
        uc.whole_if_missing = true;
        let id = claiming("conformance");
        let whole = uc.whole_key(&id).unwrap();
        let units = read_units("lines", METADATA).unwrap();
        let keys = uc.keys(&id, &units).unwrap();
        let first = units[0].name.clone();
        // every unit has a record, the whole tree has none
        let units_only = |u: &str, k: &str| {
            (u != "." && keys.get(u).map(String::as_str) == Some(k)).then_some(5)
        };
        let a = answer(&uc, &id, METADATA, false, 10, &units_only);
        let run = a.run.unwrap();
        assert!(a.skip.is_none(), "a gate with no whole record never skips");
        assert_eq!(run.record.len(), run.units.len());
        assert!(run.cached.is_empty());
        // the whole record there: every unit recorded too, so the stage is cached
        let all = |_: &str, _: &str| Some(5);
        let cached = answer(&uc, &id, METADATA, false, 10, &all);
        assert!(cached.skip.is_some());
        // not a gate stage: the old plan, a recorded unit is left out
        uc.whole_if_missing = false;
        let only_first = |u: &str, k: &str| {
            (u == first && keys.get(u).map(String::as_str) == Some(k)).then_some(5)
        };
        let b = answer(&uc, &id, METADATA, false, 10, &only_first)
            .run
            .unwrap();
        assert!(!b.record.contains(&first));
        assert!(!whole.is_empty());
    }

    /// [D] pure (Task 22 verdict, nit): a whole-tree record past the stage's `max-age` is as missing as none, so a gate
    /// run whose units are all fresh still runs everything (`jobs green --run` would loop otherwise)
    #[test]
    fn a_stale_whole_record_counts_as_missing() {
        let mut uc = claimed(tree());
        uc.whole_if_missing = true;
        uc.max_age = Some(100);
        let id = claiming("conformance");
        let whole = uc.whole_key(&id).unwrap();
        let units = read_units("lines", METADATA).unwrap();
        let keys = uc.keys(&id, &units).unwrap();
        let now = 1000;
        // every unit recorded just now; the whole-tree record at AT
        let have_at = |at: u64| {
            let (keys, whole) = (keys.clone(), whole.clone());
            move |u: &str, k: &str| {
                let unit = u != "." && keys.get(u).map(String::as_str) == Some(k);
                let all = u == "." && k == whole;
                if unit {
                    Some(now)
                } else if all {
                    Some(at)
                } else {
                    None
                }
            }
        };
        let fresh = answer(&uc, &id, METADATA, false, now, &have_at(now - 50));
        assert!(
            fresh.skip.is_some(),
            "a fresh whole record, fresh units: nothing runs"
        );
        let stale = answer(&uc, &id, METADATA, false, now, &have_at(now - 101));
        assert!(stale.skip.is_none(), "a stale whole record is missing");
        let run = stale.run.unwrap();
        assert_eq!(run.record.len(), run.units.len(), "every unit runs again");
        // no max-age: a record of any age counts
        uc.max_age = None;
        let old = answer(&uc, &id, METADATA, false, now, &have_at(1));
        assert!(old.skip.is_some());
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
        let got = recordable(&run, &rows, true);
        assert_eq!(got.len(), run.units.len());
        let run = Run {
            keep_going: true,
            ..run
        };
        let red = vec![
            Row::pass(&format!("{a}::t")),
            Row::fail(
                &format!("{}::u", run.units[1].name),
                forseti::RowClass::Assert,
            ),
        ];
        let got = recordable(&run, &red, false);
        // the failed unit is not there, and no unit without a row is (its test program may not have started)
        assert!(run.units.len() > 2);
        let units: Vec<_> = got.iter().map(|(u, _, n)| (u.clone(), *n)).collect();
        assert_eq!(units, [(a, 1)]);
        // a stage that does not claim to keep going: the run may have stopped at the failure, so nothing is recorded
        let stops = Run {
            keep_going: false,
            ..run
        };
        assert_eq!(recordable(&stops, &red, false), vec![]);
    }
}
