//! `ratatoskr store plan` and `store apply`: what this binary would do to every store file (design §6.2 step 5), read
//! without a write, and the same walk with the writes (the update runs it before the swap, so a loss the user accepted is
//! made by the build that knows the new numbers). The rows are the schema manager's own ([`urdr::schema::plan`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runstav::paths::{self, Env};
use runstav::stores::{Kind, Stores};
use serde::{Deserialize, Serialize};
use urdr::schema::{Action, Class, Place, Root, Schema};

/// What opening one file does, as a word the plan prints and the update reads back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Act {
    /// No file yet: it is made.
    Make,
    Keep,
    /// Forward, in `steps` steps.
    Migrate,
    /// A derived store, made again from its source: no backup.
    RebuildDerived,
    /// A source or live store that a rebuild empties: backed up, and only the user's answer allows it.
    RebuildLosesData,
    /// A source store newer than this binary: never written.
    RefusedNewer,
    /// A file of another application: never written.
    RefusedForeign,
}

impl Act {
    /// The words of the plan's text.
    pub fn words(self, steps: u32) -> String {
        match self {
            Act::Make => "make".into(),
            Act::Keep => "keep".into(),
            Act::Migrate if steps == 1 => "migrate 1 step".into(),
            Act::Migrate => format!("migrate {steps} steps"),
            Act::RebuildDerived => "rebuild (derived)".into(),
            Act::RebuildLosesData => "rebuild (loses data)".into(),
            Act::RefusedNewer => "refused (newer)".into(),
            Act::RefusedForeign => "refused (not ours)".into(),
        }
    }

    /// Whether the user must be told what is lost or left out.
    pub fn warns(self) -> bool {
        matches!(
            self,
            Act::RebuildLosesData | Act::RefusedNewer | Act::RefusedForeign
        )
    }
}

/// One store file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    /// The file kind (`work.db`, `code.db`, …).
    pub file: String,
    pub path: PathBuf,
    /// The number the file has (none: no file, or none that reads).
    pub found: Option<u32>,
    pub target: u32,
    pub act: Act,
    /// How many steps a `migrate` takes.
    pub steps: u32,
    /// Whether the file is backed up first.
    pub backup: bool,
    /// What fills the store again after a rebuild: `none`, `records` or `owner-pass`.
    pub refill: String,
    pub bytes: u64,
    /// The store's class: `source`, `live` or `derived`.
    pub class: String,
}

/// Every store file, and whether the backups fit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StorePlan {
    pub rows: Vec<Row>,
    /// What the backups take, bytes.
    pub backup_bytes: u64,
    /// Free bytes by folder (the data and the state folder).
    pub free: BTreeMap<PathBuf, u64>,
    pub enough_space: bool,
}

impl StorePlan {
    /// The rows whose action costs data or leaves a store out.
    pub fn warnings(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|r| r.act.warns())
    }

    /// The rows that are backed up before they change.
    pub fn backups(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|r| r.backup)
    }
}

/// The exit code of `store plan`: 5 when the backups do not fit.
pub fn exit_code(plan: &StorePlan) -> i32 {
    if plan.enough_space { 0 } else { 5 }
}

fn class_word(c: Class) -> &'static str {
    match c {
        Class::Source => "source",
        Class::Live => "live",
        Class::Derived => "derived",
    }
}

fn refill_word(r: urdr::schema::Refill) -> &'static str {
    match r {
        urdr::schema::Refill::None => "none",
        urdr::schema::Refill::Records => "records",
        urdr::schema::Refill::OwnerPass => "owner-pass",
    }
}

/// The files PATTERN names under BASE: one `*` stands for any run of characters inside one name. A temporary, `-wal`
/// or `-shm` file is not a store.
fn expand(b: &saman::Blocking, base: &Path, pattern: &str) -> Vec<PathBuf> {
    let mut found = vec![base.to_path_buf()];
    let parts: Vec<&str> = pattern.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        let mut next = Vec::new();
        for dir in &found {
            let Some((head, tail)) = part.split_once('*') else {
                next.push(dir.join(part));
                continue;
            };
            let Ok(entries) = eitri::fs::read_dir(b, dir) else {
                continue;
            };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let fits = name.len() >= head.len() + tail.len()
                    && name.starts_with(head)
                    && name.ends_with(tail);
                let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                if fits && (last != is_dir) {
                    next.push(e.path());
                }
            }
        }
        found = next;
    }
    found.retain(|p| eitri::fs::is_file(b, p) && !crate::update::clean::is_debris_store(p));
    found.sort();
    found
}

/// [`files_at`] where ENV has the stores.
#[cfg(any(test, feature = "test-support"))]
pub fn files_of(b: &saman::Blocking, env: &Env, s: &Schema) -> Vec<PathBuf> {
    let stores = Stores::of(env).expect("the numbers of the stores");
    files_at(b, env, &stores, s).expect("a schema that the owner of the paths knows")
}

/// Where a file kind's files are under ENV, with the kept ones where STORES has them: its one file (even when it is not
/// made yet), or each file its pattern finds.
pub fn files_at(
    b: &saman::Blocking,
    env: &Env,
    stores: &Stores,
    s: &Schema,
) -> villa::Result<Vec<PathBuf>> {
    Ok(match s.place {
        Place::One(..) => one_file(env, stores, s)?.into_iter().collect(),
        Place::Pattern(root, pattern) => expand(b, &base(env, root), pattern),
    })
}

fn base(env: &Env, root: Root) -> PathBuf {
    match root {
        Root::Data => paths::data_dir(env),
        Root::State => paths::state_dir(env),
    }
}

/// The store of [`Stores`] that S is the schema of; none for a store that has no number. A schema of a numbered store's
/// file that has another place than the owner of the paths is an error: number 0 of that place would be used with no word.
fn kept(s: &Schema) -> villa::Result<Option<Kind>> {
    let Place::One(root, rel) = s.place else {
        return Ok(None);
    };
    if let Some(kind) = Kind::placed(root == Root::Data, rel) {
        return Ok(Some(kind));
    }
    let named = s.file.strip_suffix(".db");
    match Kind::ALL.into_iter().find(|k| named == Some(k.name())) {
        Some(k) => Err(villa::Error::invalid(format!(
            "the {} store: its schema places it at {rel}, where the owner of the store paths does not have it",
            k.name()
        ))),
        None => Ok(None),
    }
}

/// The one file of S under ENV, also when it is not made yet; none for a kind with a file for each project. A store whose
/// folder has a number is where STORES has it.
pub fn one_file(env: &Env, stores: &Stores, s: &Schema) -> villa::Result<Option<PathBuf>> {
    let Place::One(root, rel) = s.place else {
        return Ok(None);
    };
    Ok(Some(match kept(s)? {
        Some(kind) => stores.file(kind),
        None => base(env, root).join(rel),
    }))
}

/// The free bytes of the file system that holds DIR (0 when it cannot be read).
pub fn free_bytes(b: &saman::Blocking, dir: &Path) -> u64 {
    let mut at = dir;
    // a folder that is not made yet is as free as its nearest parent
    while !eitri::fs::present(b, at) {
        match at.parent() {
            Some(p) => at = p,
            None => break,
        }
    }
    rustix::fs::statvfs(at).map_or(0, |v| v.f_bavail.saturating_mul(v.f_frsize))
}

/// [`plan_with`] over every registered schema and the real free space.
pub fn plan_all(b: &saman::Blocking, env: &Env, extra_bytes: u64) -> villa::Result<StorePlan> {
    let all: Vec<&Schema> = urdr::schema::all().collect();
    plan_with(b, env, &all, &|at| free_bytes(b, at), extra_bytes)
}

/// The plan for SCHEMAS under ENV. FREE says the free bytes under a folder; EXTRA_BYTES is what else the update needs on
/// the data folder (the new version).
pub fn plan_with(
    b: &saman::Blocking,
    env: &Env,
    schemas: &[&Schema],
    free: &dyn Fn(&Path) -> u64,
    extra_bytes: u64,
) -> villa::Result<StorePlan> {
    let stores = Stores::of(env)?;
    let mut rows = Vec::new();
    for s in schemas {
        for path in files_at(b, env, &stores, s)? {
            let r = urdr::schema::plan(b, s, &path)
                .map_err(|e| villa::Error::invalid(format!("{}: {e}", path.display())))?;
            let (act, steps) = match r.action {
                Action::Make => (Act::Make, 0),
                Action::Keep => (Act::Keep, 0),
                Action::Migrate(from) => (
                    Act::Migrate,
                    s.steps.iter().filter(|st| st.to > from).count() as u32,
                ),
                Action::RebuildDerived => (Act::RebuildDerived, 0),
                Action::RebuildLosesData => (Act::RebuildLosesData, 0),
                Action::RefusedNewer => (Act::RefusedNewer, 0),
                Action::RefusedForeign => (Act::RefusedForeign, 0),
            };
            rows.push(Row {
                file: r.file,
                path,
                found: r.found,
                target: r.target,
                act,
                steps,
                backup: r.backup,
                refill: refill_word(r.refill).into(),
                bytes: r.bytes,
                class: class_word(s.class).into(),
            });
        }
    }
    let backup_bytes: u64 = rows.iter().filter(|r| r.backup).map(|r| r.bytes).sum();
    let data = paths::data_dir(env);
    let state = paths::state_dir(env);
    let mut free_map = BTreeMap::new();
    free_map.insert(data.clone(), free(&data));
    free_map.insert(state.clone(), free(&state));
    // the backups and the new version land in the data folder
    let enough_space = free_map[&data] >= backup_bytes.saturating_add(extra_bytes);
    Ok(StorePlan {
        rows,
        backup_bytes,
        free: free_map,
        enough_space,
    })
}

/// The plan as text: a line per file, the warnings, the space.
pub fn text(plan: &StorePlan) -> String {
    let mut out = String::new();
    for r in &plan.rows {
        let found = r.found.map_or_else(|| "-".to_string(), |n| n.to_string());
        let mut line = format!(
            "  {:<28} schema {} -> {}   {}",
            r.file,
            found,
            r.target,
            r.act.words(r.steps)
        );
        if r.backup {
            line.push_str("   backup first");
        }
        if r.act == Act::RebuildLosesData || r.act == Act::RebuildDerived {
            line.push_str(&format!("   refill: {}", r.refill));
        }
        out.push_str(&line);
        out.push('\n');
    }
    for r in plan.warnings() {
        out.push_str(&warning_of(r));
        out.push('\n');
    }
    out.push_str(&format!(
        "  backups: {} MiB; free on the data folder: {} MiB{}\n",
        plan.backup_bytes >> 20,
        plan.free.iter().next().map_or(0, |(_, f)| f >> 20),
        if plan.enough_space {
            ""
        } else {
            "   NOT ENOUGH SPACE"
        }
    ));
    out
}

/// The WARNING line of a row that costs data or leaves a store out.
pub fn warning_of(r: &Row) -> String {
    match r.act {
        Act::RebuildLosesData => format!(
            "WARNING: {} ({}) is made again and its contents are lost; the backup keeps them",
            r.file,
            r.path.display()
        ),
        Act::RefusedNewer => format!(
            "WARNING: {} ({}) is newer than this build; it is left untouched and does not serve",
            r.file,
            r.path.display()
        ),
        Act::RefusedForeign => format!(
            "WARNING: {} ({}) is not a drgnx store; it is left untouched",
            r.file,
            r.path.display()
        ),
        _ => String::new(),
    }
}

/// `store plan`: print the plan; exit 0, or 5 when the backups do not fit.
pub fn run_plan(b: &saman::Blocking, env: &Env, json: bool) -> i32 {
    match plan_all(b, env, 0) {
        Ok(plan) => {
            if json {
                annall::out_line(&serde_json::to_string(&plan).unwrap_or_default());
            } else {
                annall::out_text(&text(&plan));
            }
            exit_code(&plan)
        }
        Err(e) => {
            annall::err_line(&format!("drgnx store plan: {e}"));
            1
        }
    }
}

/// What opening one file ended in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Applied {
    pub file: String,
    pub path: PathBuf,
    /// The schema manager's word: `fresh`, `current`, `migrated`, `rebuilt` or `refused`.
    pub outcome: String,
    pub why: Option<String>,
}

/// Open every file of SCHEMAS under ENV as the update does, the backups in `<data>/backup/pre-COMMIT/`: the user's answer
/// is ACCEPT_LOSS. A refused file is left as it is. With a state file, a kept store that is missing is an error.
pub fn apply_with(
    b: &saman::Blocking,
    env: &Env,
    schemas: &[&Schema],
    commit: &'static str,
    accept_loss: bool,
) -> villa::Result<Vec<Applied>> {
    let install = urdr::schema::Install {
        commit,
        backup_root: paths::data_dir(env).join("backup"),
        by: urdr::schema::By::Update { accept_loss },
        log: urdr::schema::Log::default(),
    };
    let mut out = Vec::new();
    let stores = Stores::of(env)?;
    // with a state file, each kept store must be there: looked at before the first one is opened
    for s in schemas {
        if let Some(kind) = kept(s)? {
            stores.to_open(b, kind)?;
        }
    }
    for s in schemas {
        let cfg = urdr::schema::Cfg {
            must_exist: kept(s)?.is_some() && stores.must_exist(),
            ..urdr::schema::Cfg::default()
        };
        for path in files_at(b, env, &stores, s)? {
            if !cfg.must_exist && !eitri::fs::present(b, &path) {
                continue;
            }
            let (conn, opened) = urdr::schema::open_with(b, s, &path, &install, cfg)
                .map_err(|e| villa::Error::invalid(format!("{}: {e}", path.display())))?;
            drop(conn);
            // the hub is down and this is the one connection: a migrated file is compacted (a step's deletes free its
            // pages, and `VACUUM` cannot run in the step's transaction). A failure leaves the file as it is.
            if matches!(opened, urdr::schema::Opened::Migrated { .. }) {
                match urdr::schema::compact(b, &path) {
                    Ok(c) => tracing::info!(
                        file = s.file,
                        before = c.before,
                        after = c.after,
                        "a migrated store file was compacted"
                    ),
                    Err(e) => {
                        tracing::warn!(file = s.file, error = %e, "a migrated store file was not compacted")
                    }
                }
            }
            let why = match &opened {
                urdr::schema::Opened::Refused { why, .. } => Some(format!("{why:?}")),
                urdr::schema::Opened::Rebuilt { why, .. } => Some(format!("{why:?}")),
                _ => None,
            };
            out.push(Applied {
                file: s.file.to_string(),
                path,
                outcome: opened.word().to_string(),
                why,
            });
        }
    }
    Ok(out)
}

/// `store apply [--accept-loss] [--json]`: the update's step between the backup and the swap.
pub fn run_apply(b: &saman::Blocking, env: &Env, accept_loss: bool, json: bool) -> i32 {
    let all: Vec<&Schema> = urdr::schema::all().collect();
    match apply_with(b, env, &all, crate::version::commit(), accept_loss) {
        Ok(done) => {
            if json {
                annall::out_line(&serde_json::to_string(&done).unwrap_or_default());
            } else {
                for a in &done {
                    annall::out_line(&format!("  {:<28} {}", a.file, a.outcome));
                }
            }
            0
        }
        Err(e) => {
            annall::err_line(&format!("drgnx store apply: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_numbered_store_that_its_schema_places_elsewhere_is_an_error() {
        let env = Env::new(&[(stig::HOME_VAR, "/hm")], 1);
        let stores = Stores::of(&env).expect("the stores");
        // the owner of the paths has jobs.db in the hub's folder, not at the root of the state folder
        let wrong = Schema::once("jobs.db", String::new);
        let e = one_file(&env, &stores, &wrong).expect_err("number 0 is not used with no word");
        assert!(e.message().contains("the jobs store"), "{e}");
    }
}
