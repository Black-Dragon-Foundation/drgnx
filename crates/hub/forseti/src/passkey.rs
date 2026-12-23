//! Per-unit pass records: the key of a (stage, unit), which units still need to run, and which units a finished run
//! may record (the result cache's equal for any toolchain; `docs/develop/testing.md`, "Pass records for job packs"). Pure: the tree's
//! files come as [`TreeFile`]s (path, mode, blob id), the store as a closure, time as a parameter.
//!
//! A **unit** is what the stage's preset lists (a crate, a workspace package, a Go package, a Gradle module), or the
//! whole project when it lists none ([`PROJECT`]). The key of a unit covers the stage, the platform, the resolved
//! entry, the stage's global files (outside every unit's directory), the unit's own files and those of its dependency
//! closure. Nothing here names a language or a tool.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use sha2::{Digest, Sha256};

use crate::artifact::{glob_match, inputs_match};
use crate::cachekey::Feed;
use crate::row::{Row, RowVerdict};

/// The key's schema: a change here makes every record miss once.
const SCHEMA: &str = "passkey-v2";

/// The unit of a stage whose preset lists none: the project itself.
pub const PROJECT: &str = ".";
/// A record unused for this long is pruned.
pub const PRUNE_DAYS: u64 = 14;
/// The project's pack file in the tree. It is never in a unit key: each stage's own resolved entry is in its key
/// ([`StageKey::entry_hash`]), and an edit of another stage's entry must not move it.
pub const PACK_FILE: &str = ".drgnx/jobs.toml";

/// The hash of a stage's resolved entry (TEXT, any stable rendering of it), for [`StageKey::entry_hash`].
pub fn entry_hash(text: &str) -> String {
    let mut f = Feed(Sha256::new());
    f.str(text);
    f.0.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A unit a preset's `[units]` lists: its name, its directory (relative to the project root) and the units it uses.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UnitDef {
    pub name: String,
    pub dir: String,
    pub deps: Vec<String>,
}

/// The project file's extras for a stage's keys (the shell's `RC_EXTRA_DEPS`, `RC_WHOLE_TREE`, `RC_GLOBAL_DIRS` and
/// `RC_EXTRA_FILES`). Stored in the job store's rows: every field has a default, so a row that a hub with fewer
/// fields wrote is still read (the hub of recorded keys phase 2 wrote none of `whole_tree` and `key_paths`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Extras {
    /// `(unit, dependency)`: an edge the unit lister does not know.
    pub deps: Vec<(String, String)>,
    /// Units whose key covers the whole tree.
    pub whole_tree: Vec<String>,
    /// Directories whose files are global even under a unit's directory.
    pub global_dirs: Vec<String>,
    /// Files that are global whether or not the stage's `inputs` match them.
    pub files: Vec<String>,
    /// `(unit, path prefixes)`: the files a unit *claims* (the stage's `key-paths`). With any claim, a unit's key covers
    /// its own folder, the files it claims and every file no unit claims, and none that another unit claims. Empty: the
    /// closure keys above.
    pub key_paths: Vec<(String, Vec<String>)>,
}

/// Whether PATH is PREFIX or below it.
fn under(path: &str, prefix: &str) -> bool {
    let p = prefix.trim_end_matches('/');
    path == p || path.starts_with(&format!("{p}/"))
}

/// What a stage contributes to every one of its keys.
#[derive(Clone, Default)]
pub struct StageKey<'a> {
    /// The stage's name and its options (the selection words, the flags that change what it does).
    pub stage: &'a str,
    pub options: &'a str,
    /// The image's platform digest and the toolchain identity, or the host identity for a `host` stage.
    pub platform: &'a str,
    /// The hash of the stage's resolved entry with its preset inlined.
    pub entry_hash: &'a str,
    /// The globs of the files the stage reads; none: the whole tree.
    pub inputs: &'a [String],
    /// The globs of the files that never enter a key.
    pub key_ignore: &'a [String],
}

/// One file of the frozen tree: its path, its git mode and its git blob id. A listing that a hub of the previous format
/// stored holds `[path, blob]` pairs: those decode with no mode ([`TreeFile::mode`] is `None`), and no manifest is made
/// from them. The mode is never in a declared key: only the manifest of a recording holds it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize)]
#[serde(from = "TreeFileWire")]
pub struct TreeFile {
    pub path: String,
    /// The git mode (`0o100644`, `0o100755`, `0o120000`); none: the listing is of the old format.
    pub mode: Option<u32>,
    pub blob: String,
}

/// What a stored listing row looks like: the old pair, or the triple with the mode.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum TreeFileWire {
    Pair(String, String),
    Triple(String, Option<u32>, String),
}

impl From<TreeFileWire> for TreeFile {
    fn from(w: TreeFileWire) -> TreeFile {
        match w {
            TreeFileWire::Pair(path, blob) => TreeFile {
                path,
                mode: None,
                blob,
            },
            TreeFileWire::Triple(path, mode, blob) => TreeFile { path, mode, blob },
        }
    }
}

/// A row is the triple `[path, mode, blob]`: a listing has thousands of rows, so no field names.
impl serde::Serialize for TreeFile {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&(&self.path, self.mode, &self.blob), s)
    }
}

impl TreeFile {
    /// A file of the tree with its mode.
    pub fn new(path: impl Into<String>, mode: u32, blob: impl Into<String>) -> TreeFile {
        TreeFile {
            path: path.into(),
            mode: Some(mode),
            blob: blob.into(),
        }
    }
}

/// The git mode of a file whose unix mode is ST_MODE: `0o120000` for a link, `0o100755` when the owner may execute,
/// else `0o100644`.
pub fn git_mode(st_mode: u32) -> u32 {
    if st_mode & 0o170000 == 0o120000 {
        0o120000
    } else if st_mode & 0o100 != 0 {
        0o100755
    } else {
        0o100644
    }
}

/// The digest of a listing (a hex SHA-256 over its files sorted by path, with each mode and blob): what the hub sends
/// with a job and a runner recomputes from its slot, so that a recording is made only when both hold the same tree.
pub fn listing_digest(files: &[TreeFile]) -> String {
    let mut list: Vec<&TreeFile> = files.iter().collect();
    list.sort_by(|a, b| a.path.cmp(&b.path));
    let mut f = Feed(Sha256::new());
    f.str("listing-v1");
    f.0.update((list.len() as u64).to_le_bytes());
    for t in list {
        f.str(&t.path);
        f.0.update(t.mode.unwrap_or(0).to_le_bytes());
        f.str(&t.blob);
    }
    f.0.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A piece of what a unit's key feeds, after the stage's head: a name, or a set of files.
enum Part<'a> {
    Name(String),
    Files(Vec<&'a TreeFile>),
}

/// What each unit's key feeds after the head, in order. The one place that decides which files a key covers:
/// [`unit_keys`] hashes it. Each turn of its loops over the files is a step, added to STEPS.
fn parts<'a>(
    stage: &StageKey,
    units: &[UnitDef],
    files: &'a [TreeFile],
    extras: &Extras,
    steps: &mut Steps,
) -> BTreeMap<String, Vec<Part<'a>>> {
    let n = std::cell::Cell::new(0u64);
    let out = parts_counted(stage, units, files, extras, &n);
    steps.0 = steps.0.saturating_add(n.get());
    out
}

/// [`parts`], each step added to N (a cell: the filters that count are closures).
fn parts_counted<'a>(
    stage: &StageKey,
    units: &[UnitDef],
    files: &'a [TreeFile],
    extras: &Extras,
    n: &std::cell::Cell<u64>,
) -> BTreeMap<String, Vec<Part<'a>>> {
    let step = || n.set(n.get().saturating_add(1));
    let steps = |k: usize| n.set(n.get().saturating_add(k as u64));
    // The pack file is in no key unless the stage names it in its `inputs`: the stage's own resolved entry is in
    // `entry_hash`, and an edit of another stage's entry must not move this stage's keys (cache audit, A3). A unit whose
    // tests read the file by path is keyed by the whole tree in the pack (`key-whole-tree`), as `xtask` is.
    let pack_wanted = stage.inputs.iter().any(|i| i == PACK_FILE);
    steps(files.len());
    let read: Vec<&TreeFile> = files
        .iter()
        .filter(|t| !stage.key_ignore.iter().any(|g| glob_match(g, &t.path)))
        .filter(|t| pack_wanted || t.path != PACK_FILE)
        .collect();
    let wanted = |p: &str| stage.inputs.is_empty() || inputs_match(stage.inputs, p);
    let is_extra = |p: &str| extras.files.iter().any(|e| e == p);
    if units.len() <= 1 {
        steps(read.len());
        let mine = read
            .iter()
            .copied()
            .filter(|t| wanted(&t.path) || is_extra(&t.path))
            .collect();
        return BTreeMap::from([(PROJECT.to_string(), vec![Part::Files(mine)])]);
    }
    // `key-paths`: a unit's key is its folder, what it claims and what nobody claims
    if !extras.key_paths.is_empty() {
        let claims = |p: &str, name: &str| {
            step();
            let dir = units
                .iter()
                .find(|u| u.name == name)
                .map(|u| u.dir.as_str());
            dir.is_some_and(|d| under(p, d))
                || extras
                    .key_paths
                    .iter()
                    .any(|(u, ps)| u == name && ps.iter().any(|x| under(p, x)))
        };
        let nobody = |p: &str| !units.iter().any(|u| claims(p, &u.name));
        let mut out = BTreeMap::new();
        for u in units {
            steps(read.len());
            let free = read
                .iter()
                .copied()
                .filter(|t| is_extra(&t.path) || (wanted(&t.path) && nobody(&t.path)))
                .collect();
            let mut list = vec![Part::Files(free)];
            for m in closure(units, extras, &u.name) {
                steps(read.len());
                let mine = read
                    .iter()
                    .copied()
                    .filter(|t| wanted(&t.path) && claims(&t.path, &m))
                    .collect();
                list.push(Part::Name(m));
                list.push(Part::Files(mine));
            }
            list.push(Part::Name(u.name.clone()));
            out.insert(u.name.clone(), list);
        }
        return out;
    }
    let in_global_dir = |p: &str| {
        extras.global_dirs.iter().any(|d| {
            p == d
                || p.strip_prefix(d.as_str())
                    .is_some_and(|r| r.starts_with('/'))
        })
    };
    // each file is read once: a unit owns the files below its folder, so a file's owners are the units whose folder
    // is one of the file's parent folders (one lookup each, never a walk of the tree for each unit and member; the
    // owner thread of the installed hub spent 58 s on the walk, 2026-12-21)
    let mut at_dir: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, u) in units.iter().enumerate() {
        at_dir.entry(u.dir.as_str()).or_default().push(i);
    }
    let mut owned: Vec<Vec<&TreeFile>> = vec![Vec::new(); units.len()];
    let mut global: Vec<&TreeFile> = Vec::new();
    let mut all: Vec<&TreeFile> = Vec::new();
    for t in read.iter().copied() {
        step();
        let p = t.path.as_str();
        let (want, in_global) = (wanted(p), in_global_dir(p));
        let mut has_owner = false;
        for (cut, _) in p.match_indices('/') {
            step();
            if let Some(us) = at_dir.get(&p[..cut]) {
                has_owner = true;
                if want && !in_global {
                    for &i in us {
                        step();
                        owned[i].push(t);
                    }
                }
            }
        }
        if is_extra(p) || (want && (in_global || !has_owner)) {
            global.push(t);
        }
        if want {
            all.push(t);
        }
    }
    // a member is the first unit of its name
    let mut index: HashMap<&str, usize> = HashMap::new();
    for (i, u) in units.iter().enumerate() {
        index.entry(u.name.as_str()).or_insert(i);
    }
    let mut out = BTreeMap::new();
    for u in units {
        steps(global.len());
        let mut list = vec![Part::Files(global.clone())];
        if extras.whole_tree.contains(&u.name) {
            steps(all.len());
            list.push(Part::Name("whole-tree".to_string()));
            list.push(Part::Files(all.clone()));
        } else {
            let members = closure(units, extras, &u.name);
            for m in &members {
                list.push(Part::Name(m.clone()));
                let Some(&mu) = index.get(m.as_str()) else {
                    continue;
                };
                steps(owned[mu].len());
                list.push(Part::Files(owned[mu].clone()));
            }
        }
        list.push(Part::Name(u.name.clone()));
        out.insert(u.name.clone(), list);
    }
    out
}

/// The steps a key's walk took: one for each turn of its inner loops (a file read against a unit, a folder of a file's
/// path looked up, a file fed to a hash). This crate has no clock and no threads, so it only counts; the hub's caller
/// gives the count to the control plane's work meter, which finds a walk whose work grows with the tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Steps(pub u64);

/// [`unit_keys`], and the steps its walk took added to STEPS.
pub fn unit_keys_steps(
    stage: &StageKey,
    units: &[UnitDef],
    files: &[TreeFile],
    extras: &Extras,
    steps: &mut Steps,
) -> BTreeMap<String, String> {
    let parts = parts(stage, units, files, extras, steps);
    // who is listed is an input of each unit: a file in a folder that no listed unit has is a file of every unit, so a unit
    // that leaves the listing (or joins it) moves what the others' keys must cover
    let mut listed: Vec<(&str, &str)> = match units {
        [] | [_] => vec![],
        us => us
            .iter()
            .map(|u| (u.name.as_str(), u.dir.as_str()))
            .collect(),
    };
    listed.sort_unstable();
    listed.dedup();
    let mut set = Feed(Sha256::new());
    for (name, dir) in listed {
        steps.0 = steps.0.saturating_add(1);
        set.str(name);
        set.str(dir);
    }
    let set: String = set
        .0
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    parts
        .into_iter()
        .map(|(unit, list)| {
            let mut f = Feed(Sha256::new());
            f.str(SCHEMA);
            f.str(stage.stage);
            f.str(stage.options);
            f.str(stage.platform);
            f.str(stage.entry_hash);
            f.str(&set);
            for part in list {
                match part {
                    Part::Name(n) => f.str(&n),
                    Part::Files(mut list) => {
                        // each file fed to the hash is a step
                        steps.0 = steps.0.saturating_add(list.len() as u64);
                        list.sort_by(|a, b| (&a.path, &a.blob).cmp(&(&b.path, &b.blob)));
                        f.0.update((list.len() as u64).to_le_bytes());
                        for t in list {
                            f.str(&t.path);
                            f.str(&t.blob);
                        }
                    }
                }
            }
            (
                unit,
                f.0.finalize().iter().map(|b| format!("{b:02x}")).collect(),
            )
        })
        .collect()
}

/// The key (a hex SHA-256) of every unit of a stage. A stage with no units, or one, is keyed on its inputs alone and
/// has the one unit [`PROJECT`]. FILES is the frozen tree's listing, dirty and untracked files by their frozen
/// content. The mode of a file is in no key. [`unit_keys_steps`] counts the steps of the walk too.
pub fn unit_keys(
    stage: &StageKey,
    units: &[UnitDef],
    files: &[TreeFile],
    extras: &Extras,
) -> BTreeMap<String, String> {
    unit_keys_steps(stage, units, files, extras, &mut Steps::default())
}

/// A unit and everything its key covers beyond its own files: its dependencies, those of its dependencies, and the
/// extra edges. The unit itself is in the set.
pub fn closure(units: &[UnitDef], extras: &Extras, name: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut todo = vec![name.to_string()];
    while let Some(n) = todo.pop() {
        if !seen.insert(n.clone()) {
            continue;
        }
        let own = units
            .iter()
            .filter(|u| u.name == n)
            .flat_map(|u| u.deps.iter());
        let extra = extras.deps.iter().filter(|(u, _)| *u == n).map(|(_, d)| d);
        todo.extend(own.chain(extra).cloned());
    }
    seen
}

/// The units of a stage that each have a usable record, with the key of each: the evidence that lets a stage run nothing.
/// It is never empty, and only [`Hits::of`] makes it: "no unit" is no evidence, so it cannot skip a stage.
///
/// ```compile_fail
/// // an empty set of keys gives no `Hits`: the field is private and there is no `Default`
/// let nothing = forseti::passkey::Hits(Default::default());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hits(BTreeMap<String, String>);

impl Hits {
    /// The hits of the units and keys KEYS, which the caller found a record for each of; none: KEYS names no unit.
    pub fn of(keys: BTreeMap<String, String>) -> Option<Hits> {
        (!keys.is_empty()).then_some(Hits(keys))
    }

    /// Each unit, with the key its record is at.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(u, k)| (u.as_str(), k.as_str()))
    }
}

/// What a stage's run does about its records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// The cache is off for this check (the key material could not be built): everything runs, nothing is recorded.
    Off,
    /// Every unit has a usable record: nothing runs, every stage line says `cached`.
    Cached(Hits),
    /// The keys name no unit: there is nothing that could have a record, so this is never `Cached`. The caller runs the
    /// stage whole, records nothing and says why.
    NoUnits,
    /// Something runs. SELECT: the units to select through the dialect, or none when the stage runs whole. RECORD:
    /// the units a pass records.
    Run {
        select: Option<Vec<String>>,
        record: Vec<String>,
    },
}

/// What a stage's plan reads.
pub struct PlanIn<'a> {
    /// The unit keys, or none when they could not be built.
    pub keys: Option<&'a BTreeMap<String, String>>,
    /// `--fresh`: the records are ignored (and still written).
    pub fresh: bool,
    /// The stage was filtered (`STAGE=SELECT`): never skipped, never recorded.
    pub filtered: bool,
    /// The gate's `max-age`, seconds: an older record counts as missing.
    pub max_age: Option<u64>,
    pub now: u64,
    /// The preset has a selector dialect.
    pub has_dialect: bool,
    /// `split-select = "all"`: the stage runs whole (feature unification) and records the units that had none.
    pub select_all: bool,
    /// The `at` (seconds) of the usable record of (unit, key): one written by a `mine` runner, on a pass; none when
    /// there is none.
    pub have: &'a dyn Fn(&str, &str) -> Option<u64>,
}

/// The plan of one stage.
pub fn plan(p: &PlanIn) -> Plan {
    let Some(keys) = p.keys else {
        return Plan::Off;
    };
    if p.filtered {
        return Plan::Run {
            select: None,
            record: vec![],
        };
    }
    let Some(hits) = Hits::of(keys.clone()) else {
        return Plan::NoUnits;
    };
    if p.fresh {
        return Plan::Run {
            select: None,
            record: keys.keys().cloned().collect(),
        };
    }
    let missing: Vec<String> = keys
        .iter()
        .filter(|(u, k)| match (p.have)(u, k) {
            Some(at) => !fresh_enough(at, p.now, p.max_age),
            None => true,
        })
        .map(|(u, _)| u.clone())
        .collect();
    if missing.is_empty() {
        return Plan::Cached(hits);
    }
    // with no record at all the stage runs whole: what a selection names is only what the listing named, and a whole run's
    // report shows a unit that the listing lost
    let part = missing.len() < keys.len();
    Plan::Run {
        select: (p.has_dialect && !p.select_all && part).then(|| missing.clone()),
        record: missing,
    }
}

/// One unit's share of a report: how many of its rows passed and how many failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitRows {
    pub unit: String,
    pub passed: u32,
    pub failed: u32,
}

/// The unit a row belongs to: the text before the first `::` of its name, when a unit has that name or that
/// directory. The one unit of a project of one owns every row, whatever its suite is called: a tool may name the suites
/// after files, and a red row must never be nobody's.
pub fn unit_of(row: &str, units: &[UnitDef]) -> Option<String> {
    if let [only] = units {
        return Some(only.name.clone());
    }
    let (head, _) = row.split_once("::")?;
    units
        .iter()
        .find(|u| u.name == head || u.dir == head)
        .map(|u| u.name.clone())
}

/// The rows of a report grouped by unit (`::` rule of [`unit_of`]); a row no unit owns is left out.
pub fn unit_rows(rows: &[Row], units: &[UnitDef]) -> Vec<UnitRows> {
    let mut by: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for r in rows {
        let Some(u) = unit_of(&r.name, units) else {
            continue;
        };
        let e = by.entry(u).or_default();
        match r.verdict {
            RowVerdict::Pass => e.0 += 1,
            RowVerdict::Fail => e.1 += 1,
            RowVerdict::Skip => {}
        }
    }
    by.into_iter()
        .map(|(unit, (passed, failed))| UnitRows {
            unit,
            passed,
            failed,
        })
        .collect()
}

/// How a run ended.
pub struct Outcome<'a> {
    /// The job passed (its command ended 0 and its rows judged so). No other exit code is a pass: a tool's code for "no
    /// tests" says that nothing ran, which proves nothing.
    pub passed: bool,
    /// The report's rows by unit.
    pub rows: &'a [UnitRows],
}

/// The units RECORD (a plan's) that this outcome may record, each with its test count. A pass records every unit of
/// RECORD (a unit with no rows has 0 tests); a red run records only the units whose rows all passed.
pub fn recordable(record: &[String], o: &Outcome) -> Vec<(String, u32)> {
    record
        .iter()
        .filter_map(|u| {
            let rows = o.rows.iter().find(|r| &r.unit == u);
            let tests = rows.map_or(0, |r| r.passed);
            let ok = match rows {
                Some(r) => r.failed == 0 && (o.passed || r.passed > 0),
                None => o.passed,
            };
            ok.then(|| (u.clone(), tests))
        })
        .collect()
}

/// The summary line of a stage, as the shell's `cache.txt` prints it: `STAGE: N cached, M ran: names`.
pub fn cache_line(stage: &str, cached: usize, ran: &[String]) -> String {
    format!(
        "{stage}: {cached} cached, {} ran: {}",
        ran.len(),
        ran.join(" ")
    )
    .trim_end_matches(": ")
    .to_string()
}

/// Whether a record written at AT still counts at NOW under MAX_AGE (none: forever).
pub fn fresh_enough(at: u64, now: u64, max_age: Option<u64>) -> bool {
    max_age.is_none_or(|m| now.saturating_sub(at) <= m)
}

/// Whether a record last used at LAST_HIT is pruned at NOW.
pub fn prunable(last_hit: u64, now: u64) -> bool {
    now.saturating_sub(last_hit) > PRUNE_DAYS * 24 * 3600
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::row::{Row, RowVerdict};

    mod rk;

    fn unit(name: &str, deps: &[&str]) -> UnitDef {
        UnitDef {
            name: name.into(),
            dir: format!("crates/{name}"),
            deps: deps.iter().map(|d| d.to_string()).collect(),
        }
    }

    /// [D] (2026-12-18, the c24 install) a job store row that the hub of recorded keys phase 2 wrote has no
    /// `whole_tree` and no `key_paths` (that hub had removed them); the hub that has them again reads that row with
    /// both empty, and does not take its whole runner system down with "missing field `whole_tree`"
    #[test]
    fn extras_written_without_whole_tree_or_key_paths_read_as_empty() {
        let old: Extras =
            serde_json::from_str(r#"{"deps":[["a","b"]],"global_dirs":[],"files":["f"]}"#).unwrap();
        assert_eq!(old.deps, vec![("a".to_string(), "b".to_string())]);
        assert!(old.whole_tree.is_empty());
        assert!(old.key_paths.is_empty());
        assert_eq!(old.files, vec!["f".to_string()]);
    }

    /// a <- b (b uses a), c alone.
    fn units() -> Vec<UnitDef> {
        vec![unit("a", &[]), unit("b", &["a"]), unit("c", &[])]
    }

    fn file(path: &str, blob: &str) -> TreeFile {
        TreeFile::new(path, 0o100644, blob)
    }

    fn tree() -> Vec<TreeFile> {
        [
            ("Cargo.lock", "l1"),
            ("README.md", "r1"),
            ("crates/a/src/lib.rs", "a1"),
            ("crates/a/notes.md", "an1"),
            ("crates/b/src/lib.rs", "b1"),
            ("crates/c/src/lib.rs", "c1"),
            ("docs/guide.md", "g1"),
            ("scripts/ci.sh", "s1"),
        ]
        .iter()
        .map(|(p, b)| file(p, b))
        .collect()
    }

    fn with(files: &[TreeFile], path: &str, blob: &str) -> Vec<TreeFile> {
        let mut out: Vec<TreeFile> = files.iter().filter(|t| t.path != path).cloned().collect();
        out.push(file(path, blob));
        out
    }

    fn stage<'a>(inputs: &'a [String], ignore: &'a [String]) -> StageKey<'a> {
        StageKey {
            stage: "nextest",
            options: "",
            platform: "linux-x64:sha256:aa",
            entry_hash: "e1",
            inputs,
            key_ignore: ignore,
        }
    }

    fn keys(files: &[TreeFile], extras: &Extras) -> BTreeMap<String, String> {
        unit_keys(&stage(&[], &[]), &units(), files, extras)
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// N files in each of the units' folders and N outside them.
    fn wide_tree(n: usize) -> Vec<TreeFile> {
        let mut out = vec![];
        for i in 0..n {
            for u in ["a", "b", "c"] {
                out.push(file(&format!("crates/{u}/src/f{i}.rs"), "x"));
            }
            out.push(file(&format!("docs/d{i}.md"), "x"));
        }
        out
    }

    // [D] pure (prevention D, the scale check): the key's walk counts its steps, the keys are those of `unit_keys`, and
    // the steps grow with the tree as a line (10 times the files: about 10 times the steps), so the hub's meter sees the
    // work the walk does and not only the size of its input
    #[test]
    fn the_steps_of_a_keys_walk_grow_with_the_tree_as_a_line() {
        let extras = Extras::default();
        let run = |files: &[TreeFile], extras: &Extras| {
            let mut steps = Steps::default();
            let keys = unit_keys_steps(&stage(&[], &[]), &units(), files, extras, &mut steps);
            assert_eq!(keys, unit_keys(&stage(&[], &[]), &units(), files, extras));
            steps.0
        };
        let (small, large) = (run(&wide_tree(20), &extras), run(&wide_tree(200), &extras));
        assert!(small >= 80, "every file is a step at least: {small}");
        assert!(
            large >= 8 * small && large <= 12 * small,
            "10 times the files, {small} -> {large} steps"
        );
        // the whole tree's form, and a stage with no units, count their steps too
        let whole = Extras {
            whole_tree: strs(&["a"]),
            ..Extras::default()
        };
        assert!(run(&wide_tree(20), &whole) > small);
        let mut steps = Steps::default();
        unit_keys_steps(&stage(&[], &[]), &[], &wide_tree(20), &extras, &mut steps);
        assert!(steps.0 >= 80, "{steps:?}");
    }

    // [D] pure: an edit of the pack file moves no key (A3): not a unit's, not the key of a stage with one unit, not a
    // whole-tree unit's. The stage's own entry is in `entry_hash`.
    #[test]
    fn an_edit_of_the_pack_file_moves_no_key() {
        let was = with(&tree(), PACK_FILE, "j1");
        let now = with(&tree(), PACK_FILE, "j2");
        let whole = Extras {
            whole_tree: strs(&["a"]),
            ..Extras::default()
        };
        for extras in [Extras::default(), whole] {
            assert_eq!(keys(&was, &extras), keys(&now, &extras), "{extras:?}");
        }
        // a stage with no units, with no `inputs` and with a glob that matches the file
        for inputs in [vec![], strs(&["**"])] {
            assert_eq!(
                unit_keys(&stage(&inputs, &[]), &[], &was, &Extras::default()),
                unit_keys(&stage(&inputs, &[]), &[], &now, &Extras::default()),
                "{inputs:?}"
            );
        }
        // a stage that names the file itself in its `inputs` asked for it: its key moves
        let named = strs(&[PACK_FILE]);
        assert_ne!(
            unit_keys(&stage(&named, &[]), &[], &was, &Extras::default()),
            unit_keys(&stage(&named, &[]), &[], &now, &Extras::default())
        );
        // the key still moves with another file, and with the stage's own entry
        let other = with(&was, "Cargo.lock", "l2");
        assert_ne!(
            keys(&was, &Extras::default()),
            keys(&other, &Extras::default())
        );
    }

    // [D] pure: a unit's key covers its files, its dependency closure's files and the global files
    #[test]
    fn a_unit_key_covers_its_closure_and_the_globals() {
        let base = keys(&tree(), &Extras::default());
        assert_eq!(
            base.keys().cloned().collect::<Vec<_>>(),
            strs(&["a", "b", "c"])
        );
        // a change in a: a and its dependent b move, c does not
        let t = with(&tree(), "crates/a/src/lib.rs", "a2");
        let k = keys(&t, &Extras::default());
        assert_ne!(k["a"], base["a"]);
        assert_ne!(k["b"], base["b"]);
        assert_eq!(k["c"], base["c"]);
        // a change in b moves b only
        let t = with(&tree(), "crates/b/src/lib.rs", "b2");
        let k = keys(&t, &Extras::default());
        assert_eq!(k["a"], base["a"]);
        assert_ne!(k["b"], base["b"]);
        // a global file (outside every unit directory) moves every key
        let t = with(&tree(), "Cargo.lock", "l2");
        let k = keys(&t, &Extras::default());
        assert!(base.keys().all(|u| k[u] != base[u]));
        // the stage's name, platform and entry are in every key
        let other = unit_keys(
            &StageKey {
                platform: "linux-arm64:sha256:bb",
                ..stage(&[], &[])
            },
            &units(),
            &tree(),
            &Extras::default(),
        );
        assert!(base.keys().all(|u| other[u] != base[u]));
        let other = unit_keys(
            &StageKey {
                entry_hash: "e2",
                ..stage(&[], &[])
            },
            &units(),
            &tree(),
            &Extras::default(),
        );
        assert!(base.keys().all(|u| other[u] != base[u]));
    }

    /// A key's feed as names and sorted path lists, to compare two ways of making it.
    fn normal(parts: BTreeMap<String, Vec<Part<'_>>>) -> BTreeMap<String, Vec<Vec<String>>> {
        parts
            .into_iter()
            .map(|(u, list)| {
                let list = list
                    .into_iter()
                    .map(|p| match p {
                        Part::Name(n) => vec![format!("name:{n}")],
                        Part::Files(f) => {
                            let mut v: Vec<String> =
                                f.iter().map(|t| format!("{}={}", t.path, t.blob)).collect();
                            v.sort();
                            v
                        }
                    })
                    .collect();
                (u, list)
            })
            .collect()
    }

    /// The walk `parts` made before 2026-12-21, for each unit and member over the whole tree: the reference.
    fn plain_walk<'a>(
        stage: &StageKey,
        units: &[UnitDef],
        files: &'a [TreeFile],
        extras: &Extras,
    ) -> BTreeMap<String, Vec<Part<'a>>> {
        let read: Vec<&TreeFile> = files
            .iter()
            .filter(|t| !stage.key_ignore.iter().any(|g| glob_match(g, &t.path)))
            .filter(|t| t.path != PACK_FILE)
            .collect();
        let wanted = |p: &str| stage.inputs.is_empty() || inputs_match(stage.inputs, p);
        let is_extra = |p: &str| extras.files.iter().any(|e| e == p);
        let owned = |p: &str, u: &UnitDef| p.starts_with(&format!("{}/", u.dir));
        let in_global_dir = |p: &str| {
            extras
                .global_dirs
                .iter()
                .any(|d| p == d || p.starts_with(&format!("{d}/")))
        };
        let global: Vec<&TreeFile> = read
            .iter()
            .copied()
            .filter(|t| {
                let p = t.path.as_str();
                is_extra(p)
                    || (wanted(p) && (in_global_dir(p) || !units.iter().any(|u| owned(p, u))))
            })
            .collect();
        let mut out = BTreeMap::new();
        for u in units {
            let mut list = vec![Part::Files(global.clone())];
            if extras.whole_tree.contains(&u.name) {
                list.push(Part::Name("whole-tree".to_string()));
                let all = read.iter().copied().filter(|t| wanted(&t.path)).collect();
                list.push(Part::Files(all));
            } else {
                for m in &closure(units, extras, &u.name) {
                    list.push(Part::Name(m.clone()));
                    let Some(mu) = units.iter().find(|x| &x.name == m) else {
                        continue;
                    };
                    let mine = read
                        .iter()
                        .copied()
                        .filter(|t| {
                            wanted(&t.path) && owned(&t.path, mu) && !in_global_dir(&t.path)
                        })
                        .collect();
                    list.push(Part::Files(mine));
                }
            }
            list.push(Part::Name(u.name.clone()));
            out.insert(u.name.clone(), list);
        }
        out
    }

    // [D] pure (the installed hub, 2026-12-21: the walk for each unit and member held the queue's owner for 58 s):
    // the one-pass grouping feeds every key exactly what the walk fed it, on a tree with nested unit folders, two units
    // in one folder, a global folder inside a unit, an extra file, a whole-tree unit, an extra edge, a missing member,
    // ignored files and stage inputs
    #[test]
    fn the_one_pass_grouping_feeds_each_key_what_the_walk_fed_it() {
        let dirs = |name: &str, dir: &str, deps: &[&str]| UnitDef {
            name: name.into(),
            dir: dir.into(),
            deps: deps.iter().map(|d| d.to_string()).collect(),
        };
        let units = vec![
            dirs("a", "crates/a", &[]),
            dirs("b", "crates/b", &["a", "gone"]),
            dirs("inner", "crates/b/inner", &["b"]),
            dirs("twin", "crates/a", &[]),
            dirs("w", "tools/w", &[]),
            dirs("c", "crates/c", &[]),
            dirs("a", "crates/elsewhere", &[]),
        ];
        let mut files = tree();
        for p in [
            "crates/b/inner/src/lib.rs",
            "crates/b/inner/fixtures/x.json",
            "crates/a/fixtures/y.json",
            "crates/aa/src/lib.rs",
            "crates/elsewhere/src/lib.rs",
            "tools/w/main.sh",
            "crates/c/extra.txt",
            "crates/c/target/out.o",
            "crates",
            ".drgnx/jobs.toml",
        ] {
            files.push(file(p, &format!("{p}-1")));
        }
        let extras = Extras {
            deps: vec![("c".into(), "w".into())],
            whole_tree: strs(&["w"]),
            global_dirs: strs(&["crates/b/inner/fixtures", "crates/a/fixtures"]),
            files: strs(&["crates/c/extra.txt"]),
            key_paths: vec![],
        };
        for (inputs, ignore) in [
            (vec![], vec![]),
            (strs(&["crates/**", "Cargo.lock"]), strs(&["**/target/**"])),
            (strs(&["crates/b/**"]), strs(&["*.md"])),
        ] {
            let st = stage(&inputs, &ignore);
            assert_eq!(
                normal(parts(&st, &units, &files, &extras, &mut Steps::default())),
                normal(plain_walk(&st, &units, &files, &extras)),
                "inputs {inputs:?}, ignore {ignore:?}"
            );
        }
    }

    // [D] pure: a global file the stage's inputs do not name changes nothing
    #[test]
    fn a_file_outside_the_stage_inputs_keeps_every_key() {
        let inputs = strs(&["crates/**", "Cargo.lock"]);
        let a = unit_keys(&stage(&inputs, &[]), &units(), &tree(), &Extras::default());
        let t = with(&tree(), "scripts/ci.sh", "s2");
        let b = unit_keys(&stage(&inputs, &[]), &units(), &t, &Extras::default());
        assert_eq!(a, b);
        let t = with(&tree(), "Cargo.lock", "l2");
        let c = unit_keys(&stage(&inputs, &[]), &units(), &t, &Extras::default());
        assert_ne!(a["c"], c["c"]);
    }

    // [D] pure: `key-ignore` files never enter a key, inside a unit's directory or outside
    #[test]
    fn an_ignored_file_change_keeps_every_key() {
        let ignore = strs(&["docs/**", "*.md", "crates/*/*.md"]);
        let a = unit_keys(&stage(&[], &ignore), &units(), &tree(), &Extras::default());
        for (path, blob) in [
            ("docs/guide.md", "g2"),
            ("README.md", "r2"),
            ("crates/a/notes.md", "an2"),
        ] {
            let t = with(&tree(), path, blob);
            let b = unit_keys(&stage(&[], &ignore), &units(), &t, &Extras::default());
            assert_eq!(a, b, "{path}");
        }
        // the same change without the ignore moves keys
        let plain = keys(&tree(), &Extras::default());
        let t = with(&tree(), "docs/guide.md", "g2");
        assert_ne!(plain["a"], keys(&t, &Extras::default())["a"]);
    }

    // [D] pure: a dirty or untracked file is its frozen content: a new file in a unit moves it and its dependents
    #[test]
    fn a_dirty_file_changes_its_units_key_and_its_dependents() {
        let base = keys(&tree(), &Extras::default());
        let mut t = tree();
        t.push(file("crates/a/src/new.rs", "n1"));
        let k = keys(&t, &Extras::default());
        assert_ne!(k["a"], base["a"]);
        assert_ne!(k["b"], base["b"]);
        assert_eq!(k["c"], base["c"]);
        // the order the listing comes in is not part of the key
        let mut shuffled = t.clone();
        shuffled.reverse();
        assert_eq!(keys(&shuffled, &Extras::default()), k);
    }

    // [D] pure: an extra edge, a whole-tree unit, a global directory and an extra file each widen a key
    #[test]
    fn extra_edges_and_whole_tree_units_widen_the_key() {
        let base = keys(&tree(), &Extras::default());
        // c uses a through an edge the lister does not know
        let edge = Extras {
            deps: vec![("c".into(), "a".into())],
            ..Extras::default()
        };
        let t = with(&tree(), "crates/a/src/lib.rs", "a2");
        assert_ne!(keys(&t, &edge)["c"], keys(&tree(), &edge)["c"]);
        assert_eq!(keys(&t, &Extras::default())["c"], base["c"]);
        // a whole-tree unit moves with any file
        let whole = Extras {
            whole_tree: strs(&["c"]),
            ..Extras::default()
        };
        let t = with(&tree(), "crates/b/src/lib.rs", "b2");
        assert_ne!(keys(&t, &whole)["c"], keys(&tree(), &whole)["c"]);
        // a global directory under a unit's directory moves every key
        let dirs = Extras {
            global_dirs: strs(&["crates/a/src"]),
            ..Extras::default()
        };
        let t = with(&tree(), "crates/a/src/lib.rs", "a2");
        assert_ne!(keys(&t, &dirs)["c"], keys(&tree(), &dirs)["c"]);
        // an extra file moves every key even where the stage's inputs do not match it
        let inputs = strs(&["crates/**"]);
        let file = Extras {
            files: strs(&["scripts/ci.sh"]),
            ..Extras::default()
        };
        let a = unit_keys(&stage(&inputs, &[]), &units(), &tree(), &file);
        let t = with(&tree(), "scripts/ci.sh", "s2");
        let b = unit_keys(&stage(&inputs, &[]), &units(), &t, &file);
        assert_ne!(a["c"], b["c"]);
    }

    // [D] pure: a stage with no units has the one unit, the project, keyed on its inputs alone
    #[test]
    fn a_one_unit_stage_keys_on_its_inputs() {
        let inputs = strs(&["src/**"]);
        let files = vec![file("src/a.rs", "1"), file("notes.txt", "2")];
        let a = unit_keys(&stage(&inputs, &[]), &[], &files, &Extras::default());
        assert_eq!(a.keys().cloned().collect::<Vec<_>>(), strs(&[PROJECT]));
        let b = unit_keys(
            &stage(&inputs, &[]),
            &[],
            &with(&files, "notes.txt", "3"),
            &Extras::default(),
        );
        assert_eq!(a, b);
        let c = unit_keys(
            &stage(&inputs, &[]),
            &[],
            &with(&files, "src/a.rs", "9"),
            &Extras::default(),
        );
        assert_ne!(a[PROJECT], c[PROJECT]);
    }

    #[test]
    fn the_closure_follows_dependencies_and_extra_edges() {
        let c = closure(&units(), &Extras::default(), "b");
        assert_eq!(c.into_iter().collect::<Vec<_>>(), strs(&["a", "b"]));
        let edge = Extras {
            deps: vec![("c".into(), "b".into())],
            ..Extras::default()
        };
        let c = closure(&units(), &edge, "c");
        assert_eq!(c.into_iter().collect::<Vec<_>>(), strs(&["a", "b", "c"]));
    }

    fn ks(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(u, k)| (u.to_string(), k.to_string()))
            .collect()
    }

    /// A store of (unit, key) -> at.
    fn store(rows: &[(&str, &str, u64)]) -> BTreeMap<(String, String), u64> {
        rows.iter()
            .map(|(u, k, at)| ((u.to_string(), k.to_string()), *at))
            .collect()
    }

    // [D] pure: only the units without a record run, selected through the dialect's names
    #[test]
    fn only_units_without_a_record_run() {
        let keys = ks(&[("a", "ka"), ("b", "kb"), ("c", "kc")]);
        let have = store(&[("a", "ka", 10), ("c", "OLD", 10)]);
        let look = |u: &str, k: &str| have.get(&(u.to_string(), k.to_string())).copied();
        let p = plan(&PlanIn {
            keys: Some(&keys),
            fresh: false,
            filtered: false,
            max_age: None,
            now: 100,
            has_dialect: true,
            select_all: false,
            have: &look,
        });
        assert_eq!(
            p,
            Plan::Run {
                select: Some(strs(&["b", "c"])),
                record: strs(&["b", "c"]),
            }
        );
        // every unit has a record: nothing runs
        let have = store(&[("a", "ka", 10), ("b", "kb", 10), ("c", "kc", 10)]);
        let look = |u: &str, k: &str| have.get(&(u.to_string(), k.to_string())).copied();
        let p = plan(&PlanIn {
            keys: Some(&keys),
            fresh: false,
            filtered: false,
            max_age: None,
            now: 100,
            has_dialect: true,
            select_all: false,
            have: &look,
        });
        let Plan::Cached(hits) = p else {
            panic!("{p:?}");
        };
        assert_eq!(
            hits.iter().collect::<Vec<_>>(),
            [("a", "ka"), ("b", "kb"), ("c", "kc")]
        );
    }

    // [D] pure (a listing that lost a unit kept the keys of the units it still named, so nobody saw the loss): the names and
    // folders of all the listed units are in the key of each unit; the order of the listing is not
    #[test]
    fn a_unit_that_leaves_the_listing_moves_the_key_of_each_other_unit() {
        let keys_of = |us: &[UnitDef]| {
            unit_keys(
                &stage(&strs(&["crates/**"]), &[]),
                us,
                &tree(),
                &Extras::default(),
            )
        };
        let all = keys_of(&units());
        let mut short = units();
        short.retain(|u| u.name != "c");
        let less = keys_of(&short);
        for u in ["a", "b"] {
            assert_ne!(all[u], less[u], "{u}: `c` is not listed");
        }
        // a unit in the folder of another: when it is lost, its files count as the outer unit's
        let mut nested = units();
        nested.push(UnitDef {
            name: "n".into(),
            dir: "crates/c/n".into(),
            deps: vec![],
        });
        let with_n = keys_of(&nested);
        for u in ["a", "b", "c"] {
            assert_ne!(all[u], with_n[u], "{u}: `n` is not listed");
        }
        let mut moved = units();
        moved[2].dir = "crates/elsewhere".into();
        assert_ne!(
            all["a"],
            keys_of(&moved)["a"],
            "`c` is listed at another folder"
        );
        let mut turned = units();
        turned.reverse();
        assert_eq!(all, keys_of(&turned), "the order of the lines says nothing");
    }

    // [D] pure: when no unit has a record there is nothing to leave out: the stage runs whole, so a unit that the listing
    // does not name runs too
    #[test]
    fn a_stage_with_no_record_runs_whole_and_records_every_unit() {
        let keys = ks(&[("a", "ka"), ("b", "kb")]);
        let none = |_: &str, _: &str| None;
        let p = plan(&PlanIn {
            keys: Some(&keys),
            fresh: false,
            filtered: false,
            max_age: None,
            now: 100,
            has_dialect: true,
            select_all: false,
            have: &none,
        });
        assert_eq!(
            p,
            Plan::Run {
                select: None,
                record: strs(&["a", "b"]),
            }
        );
    }

    // [D] pure (a stage of a listing that named no unit passed with no build and no run): keys that name no unit are no
    // cache hit, also with `--fresh`
    #[test]
    fn a_plan_of_no_units_is_never_cached() {
        let all = |_: &str, _: &str| Some(100);
        for fresh in [false, true] {
            let p = plan(&PlanIn {
                keys: Some(&BTreeMap::new()),
                fresh,
                filtered: false,
                max_age: None,
                now: 100,
                has_dialect: true,
                select_all: false,
                have: &all,
            });
            assert_eq!(p, Plan::NoUnits, "fresh {fresh}");
        }
    }

    // [D] pure: no dialect, or `split-select = "all"`: the stage runs whole and records the units that had none
    #[test]
    fn a_stage_without_a_dialect_runs_whole_and_records_every_unit() {
        let keys = ks(&[("a", "ka"), ("b", "kb")]);
        let have = store(&[("a", "ka", 10)]);
        let look = |u: &str, k: &str| have.get(&(u.to_string(), k.to_string())).copied();
        for (has_dialect, select_all) in [(false, false), (true, true)] {
            let p = plan(&PlanIn {
                keys: Some(&keys),
                fresh: false,
                filtered: false,
                max_age: None,
                now: 100,
                has_dialect,
                select_all,
                have: &look,
            });
            assert_eq!(
                p,
                Plan::Run {
                    select: None,
                    record: strs(&["b"]),
                },
                "dialect {has_dialect}, select-all {select_all}"
            );
        }
    }

    // [D] pure: a record older than the gate's `max-age` is missing
    #[test]
    fn a_gate_max_age_makes_an_old_record_missing() {
        assert!(fresh_enough(100, 150, Some(60)));
        assert!(!fresh_enough(100, 161, Some(60)));
        assert!(fresh_enough(0, u64::MAX / 2, None));
        let keys = ks(&[("a", "ka")]);
        let have = store(&[("a", "ka", 0)]);
        let look = |u: &str, k: &str| have.get(&(u.to_string(), k.to_string())).copied();
        let p = plan(&PlanIn {
            keys: Some(&keys),
            fresh: false,
            filtered: false,
            max_age: Some(24 * 3600),
            now: 25 * 3600,
            has_dialect: true,
            select_all: false,
            have: &look,
        });
        assert_eq!(
            p,
            Plan::Run {
                select: None,
                record: strs(&["a"]),
            }
        );
    }

    // [D] pure: `--fresh` ignores the records and still records every unit
    #[test]
    fn fresh_ignores_the_records_but_writes_them() {
        let keys = ks(&[("a", "ka"), ("b", "kb")]);
        let have = store(&[("a", "ka", 10), ("b", "kb", 10)]);
        let look = |u: &str, k: &str| have.get(&(u.to_string(), k.to_string())).copied();
        let p = plan(&PlanIn {
            keys: Some(&keys),
            fresh: true,
            filtered: false,
            max_age: None,
            now: 100,
            has_dialect: true,
            select_all: false,
            have: &look,
        });
        assert_eq!(
            p,
            Plan::Run {
                select: None,
                record: strs(&["a", "b"]),
            }
        );
    }

    // [D] pure: a filtered stage is never skipped and never recorded
    #[test]
    fn a_filtered_stage_is_never_recorded() {
        let keys = ks(&[("a", "ka")]);
        let have = store(&[("a", "ka", 10)]);
        let look = |u: &str, k: &str| have.get(&(u.to_string(), k.to_string())).copied();
        let p = plan(&PlanIn {
            keys: Some(&keys),
            fresh: false,
            filtered: true,
            max_age: None,
            now: 100,
            has_dialect: true,
            select_all: false,
            have: &look,
        });
        assert_eq!(
            p,
            Plan::Run {
                select: None,
                record: vec![],
            }
        );
    }

    // [D] pure: when the key material could not be built the cache is off: everything runs, nothing is recorded
    #[test]
    fn a_key_failure_turns_the_cache_off_for_the_check() {
        let look = |_: &str, _: &str| Some(1);
        let p = plan(&PlanIn {
            keys: None,
            fresh: false,
            filtered: false,
            max_age: None,
            now: 100,
            has_dialect: true,
            select_all: false,
            have: &look,
        });
        assert_eq!(p, Plan::Off);
    }

    fn row(name: &str, verdict: RowVerdict) -> Row {
        Row {
            name: name.into(),
            verdict,
            class: None,
            missing: vec![],
            excerpt: None,
            classname: None,
        }
    }

    // [D] pure: rows belong to the unit named before `::`, by name or by directory
    #[test]
    fn a_row_belongs_to_the_unit_named_before_the_separator() {
        let us = units();
        assert_eq!(unit_of("a::front::tests::x", &us).as_deref(), Some("a"));
        assert_eq!(unit_of("crates/b::TestB", &us).as_deref(), Some("b"));
        assert_eq!(unit_of("zzz::t", &us), None);
        assert_eq!(unit_of("no-separator", &us), None);
        let rows = unit_rows(
            &[
                row("a::t1", RowVerdict::Pass),
                row("a::t2", RowVerdict::Fail),
                row("c::t1", RowVerdict::Pass),
                row("zzz::t", RowVerdict::Pass),
            ],
            &us,
        );
        assert_eq!(
            rows,
            vec![
                UnitRows {
                    unit: "a".into(),
                    passed: 1,
                    failed: 1
                },
                UnitRows {
                    unit: "c".into(),
                    passed: 1,
                    failed: 0
                },
            ]
        );
    }

    // [D] pure: a project of one unit owns every row, also of a suite with another name and of none: a red one is its own
    #[test]
    fn a_project_of_one_unit_owns_every_row() {
        let one = [unit("a", &[])];
        for name in ["a::t", "n::x", "plain"] {
            assert_eq!(unit_of(name, &one).as_deref(), Some("a"), "{name}");
        }
        let rows = unit_rows(
            &[
                row("a::t", RowVerdict::Pass),
                row("n::x", RowVerdict::Fail),
                row("plain", RowVerdict::Pass),
            ],
            &one,
        );
        assert_eq!(
            rows,
            [UnitRows {
                unit: "a".into(),
                passed: 2,
                failed: 1
            }]
        );
    }

    // [D] pure: a red run still records the units whose tests all passed
    #[test]
    fn a_red_run_still_records_its_green_units() {
        let rows = vec![
            UnitRows {
                unit: "a".into(),
                passed: 5,
                failed: 0,
            },
            UnitRows {
                unit: "b".into(),
                passed: 2,
                failed: 1,
            },
        ];
        let got = recordable(
            &strs(&["a", "b", "c"]),
            &Outcome {
                passed: false,
                rows: &rows,
            },
        );
        // b failed; c has no rows (it did not run): only a
        assert_eq!(got, vec![("a".to_string(), 5)]);
    }

    // [D] pure: a pass records every unit asked for; a job that did not pass records nothing without rows
    #[test]
    fn a_pass_records_every_unit_asked_for_and_a_red_only_those_with_rows() {
        let rows = vec![UnitRows {
            unit: "a".into(),
            passed: 3,
            failed: 0,
        }];
        let of = |passed| {
            recordable(
                &strs(&["a", "b"]),
                &Outcome {
                    passed,
                    rows: &rows,
                },
            )
        };
        assert_eq!(of(true), vec![("a".to_string(), 3), ("b".to_string(), 0)]);
        assert_eq!(of(false), vec![("a".to_string(), 3)]);
    }

    // [D] pure: records unused for 14 days are pruned
    #[test]
    fn records_unused_for_14_days_are_pruned() {
        let day = 24 * 3600;
        assert!(!prunable(100 * day, 113 * day));
        assert!(prunable(100 * day, 115 * day));
        assert_eq!(PRUNE_DAYS, 14);
    }

    // `key-paths` (Task 40): groups of cases, each in its own folder; `records` claims one source folder.
    fn groups() -> Vec<UnitDef> {
        ["records", "system", "basics"]
            .iter()
            .map(|n| UnitDef {
                name: n.to_string(),
                dir: format!("test/conformance/{n}"),
                deps: vec![],
            })
            .collect()
    }

    fn group_tree() -> Vec<TreeFile> {
        [
            ("Cargo.lock", "l1"),
            ("test/conformance/records/a.jsonl", "ra"),
            ("test/conformance/system/a.jsonl", "sa"),
            ("test/conformance/basics/a.jsonl", "ba"),
            ("crates/hub/leidangr/src/records.rs", "rec1"),
            ("crates/hub/ratatoskr/src/hub.rs", "hub1"),
        ]
        .iter()
        .map(|(p, b)| file(p, b))
        .collect()
    }

    fn claimed() -> Extras {
        Extras {
            key_paths: vec![(
                "records".into(),
                strs(&["crates/hub/leidangr/src/records.rs"]),
            )],
            ..Extras::default()
        }
    }

    fn group_keys(files: &[TreeFile], extras: &Extras) -> BTreeMap<String, String> {
        unit_keys(&stage(&[], &[]), &groups(), files, extras)
    }

    // [D] pure: a file only `records` claims reruns `records` alone
    #[test]
    fn a_change_claimed_by_one_unit_reruns_only_it() {
        let base = group_keys(&group_tree(), &claimed());
        let t = with(&group_tree(), "crates/hub/leidangr/src/records.rs", "rec2");
        let k = group_keys(&t, &claimed());
        assert_ne!(k["records"], base["records"]);
        assert_eq!(k["system"], base["system"]);
        assert_eq!(k["basics"], base["basics"]);
    }

    // [D] pure: a file no unit claims reruns every unit
    #[test]
    fn an_unclaimed_change_reruns_every_unit() {
        let base = group_keys(&group_tree(), &claimed());
        let t = with(&group_tree(), "crates/hub/ratatoskr/src/hub.rs", "hub2");
        let k = group_keys(&t, &claimed());
        assert!(base.keys().all(|u| k[u] != base[u]));
        let t = with(&group_tree(), "Cargo.lock", "l2");
        let k = group_keys(&t, &claimed());
        assert!(base.keys().all(|u| k[u] != base[u]));
    }

    // [D] pure: a case file belongs to its folder's unit and to nobody else's key
    #[test]
    fn a_unit_folder_edit_keys_only_that_unit() {
        let base = group_keys(&group_tree(), &claimed());
        let t = with(&group_tree(), "test/conformance/system/a.jsonl", "sa2");
        let k = group_keys(&t, &claimed());
        assert_ne!(k["system"], base["system"]);
        assert_eq!(k["records"], base["records"]);
        assert_eq!(k["basics"], base["basics"]);
    }

    // [D] pure: no `key-paths`: the closure keys, as before (a file outside every folder moves every key)
    #[test]
    fn a_stage_without_key_paths_keys_by_closure() {
        let none = Extras::default();
        let base = group_keys(&group_tree(), &none);
        let t = with(&group_tree(), "crates/hub/leidangr/src/records.rs", "rec2");
        let k = group_keys(&t, &none);
        assert!(base.keys().all(|u| k[u] != base[u]), "every key moved");
        let t = with(&group_tree(), "test/conformance/system/a.jsonl", "sa2");
        let k = group_keys(&t, &none);
        assert_ne!(k["system"], base["system"]);
        assert_eq!(k["records"], base["records"]);
    }

    // [D] pure: the same tree twice finds a record for every unit: nothing runs
    #[test]
    fn the_same_tree_twice_runs_no_unit() {
        let keys = group_keys(&group_tree(), &claimed());
        let have: BTreeMap<(String, String), u64> = keys
            .iter()
            .map(|(u, k)| ((u.clone(), k.clone()), 10))
            .collect();
        let look = |u: &str, k: &str| have.get(&(u.to_string(), k.to_string())).copied();
        let again = group_keys(&group_tree(), &claimed());
        let p = plan(&PlanIn {
            keys: Some(&again),
            fresh: false,
            filtered: false,
            max_age: None,
            now: 100,
            has_dialect: true,
            select_all: false,
            have: &look,
        });
        assert_eq!(p, Plan::Cached(Hits::of(again).unwrap()));
    }
}
