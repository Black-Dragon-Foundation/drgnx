//! Records (`docs/develop/records.md`): a project's record files adopted into the graph (the files and the store
//! backed up first, then `saga`'s graph operations with `Origin::Imported`, then the notice), and kept in step with it
//! both ways by [`Views::sync`]: a three-way merge per piece against what the hub last wrote or read, under a lock
//! per file, re-reading the file just before the rename.  After each sync the paragraph comments on the file's records
//! find their paragraphs again (`work::comments::reanchor`).  A hand edit is applied; a piece both sides changed keeps
//! the file's text and is flagged until it is resolved.  The hub never commits the files.

pub mod adopt;
pub mod disk;
mod ignore;
pub mod mirror;
pub mod moves;
mod paths;
pub mod read;
pub mod render;
pub mod runs;
pub mod structure;
pub mod watch;
pub mod worker;
pub mod write;

use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
use ignore::{GitIgnore, Ignore};
// the graph-side helpers live with the seam; `write` reaches them as `super::…`
use norn::deny::{DenyList, RootVerdict, Verdict};
use norn::store::CoordDb;
use runstav::methods::records::{
    ByPath, Conflict, ForgetRootParams, Forgotten, ImportParams, ImportReport, ImportedFile, Keep,
    RecordKind, RecordsConflict, RecordsNotice, ResolveParams, Resolved, SkipWhy, Skipped,
    ViewStatus, ViewWritten, Views as ViewsAnswer,
};
use runstav::wire::{Error, ErrorCode};
use saga::import::{self, AnyDoc, GraphOp};
use saga::merge::{self, Base};
use saga::{status, view};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use structure::{apply_acts, diff, link_structure};
use urdr::graph::entity::{self, Changes, EntityNew, Origin};
use urdr::graph::link;
use urdr::graph::{Class, TxMeta};

/// The quiet time after the last change of a file's records (or of the file) before the two are merged.
pub const DEBOUNCE: Duration = Duration::from_millis(300);

/// How many times a merge starts over when the file changed while it ran, before the file is left `busy` until the
/// next change.
const TRIES: usize = 3;

/// How many of a piece's last texts the base remembers (a stale editor save brings back one of them).
const BASE_KEEP: usize = 8;

/// A record file bigger than this is skipped and listed (by its size; it is never read).
pub const MAX_RECORD_BYTES: u64 = 2 * 1024 * 1024;

/// What a sync of one file did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Flush {
    /// The file was written; its hash.
    Written(String),
    /// The file already had the merged text.
    Unchanged,
    /// The file is not rewritten before its project's notice went out.
    Waiting,
    /// The file kept changing while the merge ran: tried again at the next change.
    Busy,
}

/// The graph's pieces of a file, by id: what the hub last wrote or read of each.
type Bases = HashMap<String, Base>;

/// A hook the tests run between a merge's read of the file and its write.
#[cfg(test)]
type BeforeWrite = Arc<dyn Fn(&Path) + Send + Sync>;

#[derive(Default)]
struct State {
    /// Path -> (hash of the text the hub last wrote or read, when).
    written: HashMap<PathBuf, (String, f64)>,
    /// Path -> the base of every piece.
    bases: HashMap<PathBuf, Bases>,
    /// Path -> its lock: one merge of a file at a time.
    gates: HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>,
    timers: HashMap<PathBuf, crate::clock::Spawned<()>>,
    #[cfg(test)]
    before_write: Option<BeforeWrite>,
}

/// What a file's paragraph comments do after it synced: find their paragraphs again (`work::comments::reanchor`, above
/// this crate; the hub sets it once with [`Views::set_reanchor`]).
pub type Reanchor = Arc<
    dyn for<'a> Fn(
            &'a CoordDb,
            &'a Path,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<usize, norn::store::CoordError>>
                    + Send
                    + 'a,
            >,
        > + Send
        + Sync,
>;

/// The files kept in step and what the hub knows of each.  Cheap to clone.
#[derive(Default, Clone)]
pub struct Views {
    state: Arc<Mutex<State>>,
    reanchor: Arc<std::sync::OnceLock<Reanchor>>,
    /// The hub's settings, for `records.adopt` (the hub binds them once; unbound, every folder is adopted).
    settings: Arc<std::sync::OnceLock<Arc<hattr::Settings>>>,
}

fn now() -> f64 {
    crate::clock::wall_secs()
}

fn err(msg: impl ToString) -> Error {
    Error {
        code: ErrorCode::Internal,
        message: msg.to_string(),
        path: None,
    }
}

fn meta() -> TxMeta {
    TxMeta::new("hub", Class::System, "records")
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    saman::lock(m)
}

fn kind_name(k: RecordKind) -> String {
    serde_json::to_value(k)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn kind_of(name: &str) -> Option<RecordKind> {
    serde_json::from_value(json!(name)).ok()
}

/// A record file found under the org folder.
struct Found {
    path: PathBuf,
    kind: RecordKind,
    parse: &'static str,
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
}

fn found(path: PathBuf, kind: RecordKind) -> Found {
    Found {
        parse: parse_of(kind),
        path,
        kind,
    }
}

/// The `saga` parser of a kind of file.
fn parse_of(kind: RecordKind) -> &'static str {
    match kind {
        RecordKind::Specs => "spec",
        RecordKind::Plans => "plan",
        RecordKind::Ledgers => "ledger",
        RecordKind::Deferred => "deferred",
        RecordKind::BuildBoard => "board-md",
        RecordKind::Board => "org",
        RecordKind::Decisions => "decision",
    }
}

/// What keeps a file of ROOT out of the import: the records' own ignore list (silently), then the size limit and git's
/// ignore rules (the file is listed as skipped).
struct Rules<'a> {
    root: &'a Path,
    ign: &'a Ignore,
    git: &'a GitIgnore,
}

impl Rules<'_> {
    /// P is on the records' ignore list.
    fn ignored(&self, p: &Path, is_dir: bool) -> bool {
        p.strip_prefix(self.root)
            .is_ok_and(|rel| self.ign.ignored(rel, is_dir))
    }

    /// Why the file P is skipped: over [`MAX_RECORD_BYTES`] (by its size, never read), or git-ignored (a file outside
    /// the root, a spec a plan names elsewhere, only by its size).
    fn limit(&self, p: &Path) -> Option<SkipWhy> {
        if std::fs::metadata(p).is_ok_and(|m| m.len() > MAX_RECORD_BYTES) {
            return Some(SkipWhy::TooBig);
        }
        p.strip_prefix(self.root)
            .is_ok_and(|rel| self.git.ignored(rel, false))
            .then_some(SkipWhy::GitIgnored)
    }
}

fn skipped(p: &Path, why: SkipWhy) -> Skipped {
    Skipped {
        path: p.to_string_lossy().into_owned(),
        why,
    }
}

/// The record files of ROOT: specs under `docs/specs/`, plans and ledgers under `docs/plans/`, decision records under
/// `docs/decisions/` and `docs/adr/`, `DEFERRED.md`, `BUILD-BOARD.md`; `board.org` only when ONLY names it.  And the
/// record files left out: over the size limit or git-ignored.
fn discover(
    root: &Path,
    only: Option<RecordKind>,
    ign: &Ignore,
    git: &GitIgnore,
) -> (Vec<Found>, Vec<Skipped>) {
    let rules = Rules { root, ign, git };
    let mut out = Vec::new();
    let mut skips = Vec::new();
    let mut take = |p: PathBuf, kind: RecordKind, out: &mut Vec<Found>| match rules.limit(&p) {
        Some(why) => skips.push(skipped(&p, why)),
        None => out.push(found(p, kind)),
    };
    for (dir, kind) in [
        ("docs/specs", RecordKind::Specs),
        ("docs/plans", RecordKind::Plans),
        ("docs/decisions", RecordKind::Decisions),
        ("docs/adr", RecordKind::Decisions),
    ] {
        let mut md = Vec::new();
        walk(&root.join(dir), &mut md);
        md.sort();
        for p in md.into_iter().filter(|p| !rules.ignored(p, false)) {
            let ledger = kind == RecordKind::Plans && p.to_string_lossy().ends_with(".ledger.md");
            take(p, if ledger { RecordKind::Ledgers } else { kind }, &mut out);
        }
    }
    for (name, kind) in [
        ("DEFERRED.md", RecordKind::Deferred),
        ("BUILD-BOARD.md", RecordKind::BuildBoard),
        ("board.org", RecordKind::Board),
    ] {
        let p = root.join(name);
        if p.is_file() && (kind != RecordKind::Board || only == Some(RecordKind::Board)) {
            take(p, kind, &mut out);
        }
    }
    // what the Lisp scan's walk met: plans, specs and ledgers anywhere under the root (see [`walk_scan`])
    let mut met = Vec::new();
    let mut met_skips = Vec::new();
    walk_scan(&rules, root, 7, false, &mut met, &mut met_skips);
    met.sort_by(|a, b| a.0.cmp(&b.0));
    for (p, kind) in met {
        if !out.iter().any(|f| f.path == p) {
            out.push(found(p, kind));
        }
    }
    // a spec a plan names outside a `specs/` folder is read while a plan names it (and goes with its last plan)
    let plans: Vec<PathBuf> = out
        .iter()
        .filter(|f| f.kind == RecordKind::Plans)
        .map(|f| f.path.clone())
        .collect();
    for plan in plans {
        if let Some(spec) = plan_spec_of(&plan)
            && spec.extension().is_some_and(|e| e == "md" || e == "org")
            && !rules.ignored(&spec, false)
            && !out.iter().any(|f| f.path == spec)
        {
            take(spec, RecordKind::Specs, &mut out);
        }
    }
    out.retain(|f| only.is_none_or(|o| o == f.kind));
    skips.extend(met_skips);
    skips.sort_by(|a, b| a.path.cmp(&b.path));
    skips.dedup_by(|a, b| a.path == b.path);
    (out, skips)
}

/// The folders the scan never enters (dot folders are entered: ledgers live in `.superpowers`).
const SKIP: &[&str] = &[
    ".git",
    "node_modules",
    "eln-cache",
    "elpa",
    "target",
    "dist",
    "build",
];

/// `### Task N:` headings of a plan: `### Task 14:`, `### Task 14b.` (a task between 14 and 15), `### Task A1 (now): ...`.
fn task_heading() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"(?m)^### Task ([0-9]+[a-z]?|[A-Z][0-9]*)(?:[:.]| |$) *(.*)$")
            .expect("a fixed pattern")
    })
}

/// Whether TEXT has a task heading outside its code fences (a heading in an example is no task).
fn has_tasks(text: &str) -> bool {
    let mut fenced = false;
    let mut open = String::new();
    for l in text.lines() {
        if l.trim_start().starts_with("```") {
            fenced = !fenced;
            open.push('\n');
        } else if fenced {
            open.push('\n');
        } else {
            open.push_str(l);
            open.push('\n');
        }
    }
    task_heading().is_match(&open)
}

/// The kind of record FILE is under ROOT, by its path under ROOT alone: `*.ledger.md` and
/// `.superpowers/sdd/*/progress.md` are ledgers, a markdown under a `plans/` folder with task headings a plan, one under
/// a `specs/` folder a spec (`drgnx-work--classify`).
fn classify(file: &Path, root: &Path) -> Option<RecordKind> {
    match candidate(file, root)? {
        RecordKind::Plans => {
            let text = crate::fsio::read_to_string(file).ok()?;
            has_tasks(&text).then_some(RecordKind::Plans)
        }
        kind => Some(kind),
    }
}

/// What [`classify`] would make of FILE without reading it: a markdown under a `plans/` folder may be a plan.
fn candidate(file: &Path, root: &Path) -> Option<RecordKind> {
    let rel = file.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let name = parts.last()?;
    if name.ends_with(".ledger.md") {
        return Some(RecordKind::Ledgers);
    }
    if name == "progress.md"
        && parts.iter().any(|p| p == "sdd")
        && parts.iter().any(|p| p == ".superpowers")
    {
        return Some(RecordKind::Ledgers);
    }
    if !name.ends_with(".md") {
        return None;
    }
    if parts.iter().any(|p| p == "plans") {
        return Some(RecordKind::Plans);
    }
    parts
        .iter()
        .any(|p| p == "specs")
        .then_some(RecordKind::Specs)
}

/// Every plan, spec and ledger under DIR (a folder of ROOT), at most DEPTH folders down, links not followed.  Inside a
/// linked git worktree (its `.git` a file) only its ledgers count: its plans and specs are copies
/// (`drgnx-work--walk`).  `.claude/tmp` is not entered, nor a git-ignored folder; a record file over the size limit or
/// git-ignored goes to SKIPS.
fn walk_scan(
    rules: &Rules<'_>,
    dir: &Path,
    depth: u32,
    ledgers_only: bool,
    out: &mut Vec<(PathBuf, RecordKind)>,
    skips: &mut Vec<Skipped>,
) {
    let root = rules.root;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        let name = e.file_name().to_string_lossy().into_owned();
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let in_claude = dir.file_name().is_some_and(|n| n == ".claude");
            let ignored = rules.ignored(&p, true)
                || p.strip_prefix(root)
                    .is_ok_and(|rel| rules.git.ignored(rel, true));
            if depth > 0
                && !ignored
                && !SKIP.contains(&name.as_str())
                && !(name == "tmp" && in_claude)
            {
                let linked = std::fs::symlink_metadata(p.join(".git")).is_ok_and(|m| m.is_file());
                walk_scan(rules, &p, depth - 1, ledgers_only || linked, out, skips);
            }
        } else if meta.is_file()
            && !rules.ignored(&p, false)
            && let Some(cand) = candidate(&p, root)
            && (!ledgers_only || cand == RecordKind::Ledgers)
        {
            if let Some(why) = rules.limit(&p) {
                skips.push(skipped(&p, why));
            } else if let Some(kind) = classify(&p, root) {
                out.push((p, kind));
            }
        }
    }
}

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn today(at: f64) -> String {
    let (y, m, d) = civil((at / 86_400.0).floor() as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// P with `.` and `..` resolved by its text alone (a `..` at `/` stays there).
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push(c);
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// P with its longest existing head resolved through links (`canonicalize`) and the rest, which does not exist yet, kept.
fn canonical_beyond(p: &Path) -> PathBuf {
    let mut head = p;
    let mut tail = Vec::new();
    loop {
        if let Ok(mut c) = head.canonicalize() {
            c.extend(tail.iter().rev());
            return c;
        }
        match (head.parent(), head.file_name()) {
            (Some(up), Some(name)) => {
                tail.push(name);
                head = up;
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// Copy every file in FOUND to a new `<hub>/records-backup/<date>[-n]/` (the path relative to ROOT kept; a file outside
/// ROOT under `outside/` by its absolute path).  Every target is checked before anything is written: one that is not
/// inside the backup folder, or is its own source (by its text or through links), stops the import with an error.
fn backup(hub: &Path, root: &Path, found: &[Found], at: f64) -> Result<PathBuf, Error> {
    let base = hub.join("records-backup");
    let date = today(at);
    let mut dir = base.join(&date);
    let mut n = 1;
    while dir.exists() {
        n += 1;
        dir = base.join(format!("{date}-{n}"));
    }
    let real_dir = canonical_beyond(&dir);
    let mut copies = Vec::new();
    for f in found {
        // a file outside the root (a spec a plan names elsewhere) goes under `outside/` by its absolute path: joined
        // as it is, the absolute path would replace the backup folder and the copy would empty the file onto itself
        let rel = match f.path.strip_prefix(root) {
            Ok(rel) => rel.to_path_buf(),
            Err(_) => Path::new("outside").join(f.path.strip_prefix("/").unwrap_or(&f.path)),
        };
        let to = lexical(&dir.join(&rel));
        let real_to = canonical_beyond(&to);
        let inside = to.starts_with(&dir) && to != dir && real_to.starts_with(&real_dir);
        let itself = to == lexical(&f.path)
            || f.path
                .canonicalize()
                .is_ok_and(|real_from| real_from == real_to);
        if !inside || itself {
            return Err(err(format!(
                "backup: {} would be copied {}; nothing imported",
                f.path.display(),
                if itself {
                    "onto itself"
                } else {
                    "outside the backup folder"
                }
            )));
        }
        copies.push((&f.path, to, rel));
    }
    for (from, to, rel) in copies {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| err(format!("backup: {e}")))?;
        }
        std::fs::copy(from, &to).map_err(|e| err(format!("backup of {}: {e}", rel.display())))?;
    }
    Ok(dir)
}

/// A piece's entity data: where it is (its file, kind, key and place) and, for a plan's task, its fields.
pub(super) fn data_of(op: &GraphOp, file: &Path, kind: RecordKind) -> Value {
    let r = json!({
        "seq": op.seq, "role": op.role, "key": op.key,
        "file": file.to_string_lossy(), "kind": kind_name(kind),
    });
    let mut d = json!({"records": r});
    // a plan's or spec's head names its view file (the `node` view's path, `work_status`'s)
    if op.seq == 0 && matches!(op.kind, "plan" | "spec" | "decision") {
        d["path"] = json!(file.to_string_lossy());
    }
    if let Some(t) = &op.task {
        d["number"] = json!(t.number);
        d["steps"] = json!(
            t.steps
                .iter()
                .map(|(done, text)| json!({"done": done, "text": text}))
                .collect::<Vec<_>>()
        );
        for (k, v) in [
            ("role", &t.role),
            ("model", &t.model),
            ("interfaces", &t.interfaces),
        ] {
            if let Some(v) = v {
                d[k] = json!(v);
            }
        }
        if !t.files.is_empty() {
            d["files"] = json!(owned_files(&t.files));
        }
    }
    if !op.owns.is_empty() {
        let lanes: serde_json::Map<String, Value> = op
            .owns
            .iter()
            .map(|(lane, paths)| (lane.clone(), json!(paths)))
            .collect();
        d["owns"] = Value::Object(lanes);
    }
    if let Some(repo) = &op.repo {
        let dir = file.parent().unwrap_or(Path::new("/"));
        d["repo"] = json!(dir.join(repo).to_string_lossy());
    }
    d
}

/// The paths a task's `**Files:**` line names, as its data keeps them.
fn owned_files(files: &[String]) -> Vec<String> {
    files.to_vec()
}

/// Read, parse and diff one file; apply the diff unless DRY (through the seam, [`structure::apply_text`]).  Answers
/// the report row.
async fn import_one(
    db: &CoordDb,
    f: &Found,
    dry: bool,
    back: bool,
    meta: TxMeta,
) -> Result<ImportedFile, Error> {
    let text = crate::fsio::read_to_string(&f.path)
        .map_err(|e| err(format!("{}: {e}", f.path.display())))?;
    let doc: AnyDoc = import::parse(f.parse, view::strip_header(&text))
        .ok_or_else(|| err("unknown record kind"))?;
    let ops = import::ops(&doc, &f.path);
    let root = ops.first().map(|o| o.id.clone());
    let source = f.path.to_string_lossy().into_owned();
    if dry {
        let data: Vec<Value> = ops.iter().map(|o| data_of(o, &f.path, f.kind)).collect();
        let done = db
            .read(move |c| {
                let acts = diff(c, &ops, &data)?;
                apply_acts(acts, &ops, &data, None)
            })
            .await
            .map_err(fail)?;
        return Ok(ImportedFile {
            path: source,
            kind: f.kind,
            entity: root,
            entities: done.entities(),
            ops: done.ops(),
        });
    }
    // a file that was forgotten and is back (no adoption mark left): what it had comes back with it
    if back {
        let ids: Vec<String> = ops.iter().map(|o| o.id.clone()).collect();
        let retired = db
            .read(move |c| {
                let mut out = Vec::new();
                for id in &ids {
                    if let Some(e) = entity::by_id(c, id)?
                        && e.retired_tx.is_some()
                    {
                        out.push(e.n);
                    }
                }
                Ok(out)
            })
            .await
            .map_err(fail)?;
        if !retired.is_empty() {
            db.write(crate::records::meta(), move |tx| {
                for n in retired {
                    entity::unretire(tx, n)?;
                }
                Ok(())
            })
            .await
            .map_err(fail)?;
        }
    }
    let a = structure::apply_text_as(db, &f.path, f.kind, &text, meta)
        .await
        .map_err(structure::wire_of)?;
    let entities = (a.created.len() + a.updated.len()) as u64;
    Ok(ImportedFile {
        path: source,
        kind: f.kind,
        entity: root,
        entities,
        ops: entities + a.retired.len() as u64,
    })
}

/// A graph piece of a file.
struct Piece {
    n: i64,
    id: String,
    kind: String,
    role: String,
    status: Option<String>,
    body: String,
    ver: i64,
    data: Value,
}

impl Piece {
    fn seq(&self) -> Option<u64> {
        self.data["records"]["seq"].as_u64()
    }
}

/// The live pieces of the file at PATH from the graph, in order.
async fn pieces(db: &CoordDb, path: &Path) -> Result<Vec<Piece>, Error> {
    let key = import::source_key(path);
    db.read(move |c| {
        let mut st = c.prepare(
            "select n, id, kind, status, coalesce(body, ''), data, ver from entity \
             where source = ?1 and retired_tx is null order by json_extract(data, '$.records.seq'), n",
        )?;
        let rows = st
            .query_map([&key], |r| {
                let data: String = r.get(5)?;
                let data: Value = serde_json::from_str(&data).unwrap_or_default();
                Ok(Piece {
                    n: r.get(0)?,
                    id: r.get(1)?,
                    kind: r.get(2)?,
                    role: data["records"]["role"].as_str().unwrap_or("").to_owned(),
                    status: r.get(3)?,
                    body: r.get(4)?,
                    ver: r.get(6)?,
                    data,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .await
    .map_err(fail)
}

/// The kind of the file at PATH, from its pieces (none when the graph has none).
fn kind_in(ps: &[Piece]) -> Option<RecordKind> {
    ps.iter()
        .find_map(|p| p.data["records"]["kind"].as_str().and_then(kind_of))
}

/// Graph statuses written into the text of their pieces (a graph-only change reaches the file): true when a body
/// changed.
async fn sync_bodies(db: &CoordDb, path: &Path) -> Result<bool, Error> {
    let mut ups = Vec::new();
    for p in pieces(db, path).await? {
        if let Some(want) = &p.status
            && let Some(b) = status::with_status(&p.kind, &p.role, &p.body, want)
            && b != p.body
        {
            ups.push((p.n, b));
        }
    }
    if ups.is_empty() {
        return Ok(false);
    }
    db.write(meta(), move |tx| {
        for (n, b) in ups {
            entity::update(
                tx,
                n,
                None,
                Changes {
                    body: Some(Some(b)),
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    })
    .await
    .map_err(fail)?;
    Ok(true)
}

pub use stofn::fsio::write_atomic;

/// What the records tell the editors.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewEvent {
    Written(ViewWritten),
    Notice(RecordsNotice),
    Conflict(RecordsConflict),
}

impl ViewEvent {
    /// The event's name and body, as broadcast.
    pub fn parts(&self) -> (&'static str, Value) {
        match self {
            ViewEvent::Written(w) => ("view-written", serde_json::to_value(w).unwrap_or_default()),
            ViewEvent::Notice(n) => (
                "records-notice",
                serde_json::to_value(n).unwrap_or_default(),
            ),
            ViewEvent::Conflict(c) => (
                "records-conflict",
                serde_json::to_value(c).unwrap_or_default(),
            ),
        }
    }
}

fn kv_get(c: &urdr::Connection, key: &str) -> Option<String> {
    c.query_row("select value from kv where key = ?1", [key], |r| r.get(0))
        .ok()
}

async fn kv_put(db: &CoordDb, pairs: Vec<(String, Option<String>)>) -> Result<(), Error> {
    if pairs.is_empty() {
        return Ok(());
    }
    db.write(meta(), move |tx| {
        for (k, v) in &pairs {
            match v {
                Some(v) => tx.sql().execute(
                    "insert or replace into kv (key, value) values (?1, ?2)",
                    (k, v),
                )?,
                None => tx.sql().execute("delete from kv where key = ?1", [k])?,
            };
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// KEY set to VALUE (none: removed), with no write when it already is.
async fn kv_set(db: &CoordDb, key: String, value: Option<String>) -> Result<(), Error> {
    let k = key.clone();
    let now = db.read(move |c| Ok(kv_get(c, &k))).await.map_err(fail)?;
    if now == value {
        return Ok(());
    }
    kv_put(db, vec![(key, value)]).await
}

pub fn adopted_key(path: &Path) -> String {
    format!("records-adopted:{}", path.to_string_lossy())
}

/// The files the last full import of ROOT skipped (`[Skipped]` as JSON).
fn skipped_key(root: &Path) -> String {
    format!("records-skipped:{}", root.to_string_lossy())
}

/// Whether ROOT may be adopted: `records.adopt` is on for its project, and neither it nor a folder above it was
/// forgotten (the project-local files of the settings say so).
async fn adopt_on(views: &Views, root: &Path) -> Result<bool, Error> {
    let Some(settings) = views.settings.get().cloned() else {
        return Ok(true);
    };
    let root = lexical(root);
    crate::clock::blocking(move || !settings.adopt_off(&root))
        .await
        .map_err(|e| err(format!("records.adopt: {e}")))
}

/// The folders below ROOT that were forgotten (`records.adopt` off): an import of ROOT leaves them alone.
async fn forgotten_below(views: &Views, root: &Path) -> Result<Vec<PathBuf>, Error> {
    let Some(settings) = views.settings.get().cloned() else {
        return Ok(Vec::new());
    };
    let root = lexical(root);
    crate::clock::blocking(move || {
        settings
            .forgotten_roots()
            .into_iter()
            .filter(|f| f != &root && f.starts_with(&root))
            .collect()
    })
    .await
    .map_err(|e| err(format!("records.adopt: {e}")))
}

/// The records of the file at PATH retired, with the links and rulings it made, and its marks dropped (so it is adopted
/// afresh if it comes back).  How many of its pieces were live.
async fn forget_file(db: &CoordDb, path: &Path) -> Result<u64, Error> {
    let p = path.to_string_lossy().into_owned();
    let source = import::source_key(path);
    let marks = [
        adopted_key(path),
        format!("records-base:{p}"),
        format!("records-view:{p}"),
    ];
    db.write(meta(), move |tx| {
        let live: Vec<i64> = {
            let mut q = tx
                .sql()
                .prepare("select n from entity where source = ?1 and retired_tx is null")?;
            q.query_map([&source], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        for n in &live {
            entity::retire(tx, *n)?;
        }
        // the links the file made (a ledger's commits, a board's items) and the rulings it gave go with it
        link::retire_by_source(tx, &p)?;
        let rulings: Vec<i64> = {
            let mut q = tx.sql().prepare(
                "select n from entity where kind = 'ruling' and retired_tx is null and json_extract(data, '$.ledger') = ?1",
            )?;
            q.query_map([&p], |r| r.get(0))?.collect::<Result<_, _>>()?
        };
        for n in rulings {
            entity::retire(tx, n)?;
        }
        for k in &marks {
            tx.sql().execute("delete from kv where key = ?1", [k])?;
        }
        Ok(live.len() as u64)
    })
    .await
    .map_err(fail)
}

/// The records of ROOT that went: a file the import adopted before, under ROOT, that is not there now (deleted), or is a
/// plan, spec or ledger no longer found (a spec no plan names any more) has its entities retired, and is adopted again
/// if it comes back (`a-rescan-forgets-what-left`).  A file the import now skips (SKIPS: too big, git-ignored) goes
/// too, its text untouched.  The board and the other named files are never forgotten here otherwise.
async fn forget_gone(
    db: &CoordDb,
    root: &Path,
    found: &[Found],
    skips: &[Skipped],
) -> Result<(), Error> {
    let keys: Vec<String> = db
        .read(|c| {
            let mut q = c.prepare("select key from kv where key like 'records-adopted:%'")?;
            Ok(q.query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(fail)?;
    for key in keys {
        let Some(p) = key.strip_prefix("records-adopted:") else {
            continue;
        };
        let path = PathBuf::from(p);
        if !path.starts_with(root) || found.iter().any(|f| f.path == path) {
            continue;
        }
        // a view's records are the source: a deleted view is written again (the watcher), never forgotten
        if adopt::is_view(db, &path)
            .await
            .map_err(structure::wire_of)?
        {
            continue;
        }
        let kind = kind_in(&pieces(db, &path).await?);
        let leaves = !path.exists()
            || skips.iter().any(|s| s.path == p)
            || matches!(
                kind,
                Some(RecordKind::Specs | RecordKind::Plans | RecordKind::Ledgers)
            );
        if !leaves {
            continue;
        }
        forget_file(db, &path).await?;
        // the plan beside a ledger that went is read again
        if let Some((plan, ledger)) = plan_and_ledger(&path)
            && ledger == path
            && !path.exists()
        {
            clear_ledger_marks(db, &plan).await?;
        }
    }
    Ok(())
}

/// The notice listing the file at PATH went out: the hub may rewrite it.
async fn noticed(db: &CoordDb, path: &Path) -> Result<bool, Error> {
    let key = adopted_key(path);
    db.read(move |c| Ok(kv_get(c, &key).is_some()))
        .await
        .map_err(fail)
}

/// Whether the file at PATH, adopted under a root (the mark holds it), is git-ignored there now.  A mark without a
/// root (a file adopted through a write) or a root whose rules cannot be read says no.
async fn ignored_now(db: &CoordDb, path: &Path) -> Result<bool, Error> {
    let key = adopted_key(path);
    let root = db
        .read(move |c| Ok(kv_get(c, &key)))
        .await
        .map_err(fail)?
        .map(PathBuf::from)
        .filter(|r| r.is_absolute());
    let Some(root) = root else {
        return Ok(false);
    };
    let Ok(rel) = path.strip_prefix(&root) else {
        return Ok(false);
    };
    Ok(GitIgnore::load(&root).is_ok_and(|g| g.ignored(rel, false)))
}

fn base_json(b: &Bases) -> String {
    let m: serde_json::Map<String, Value> = b
        .iter()
        .map(|(id, b)| (id.clone(), json!([b.ver, b.hashes])))
        .collect();
    Value::Object(m).to_string()
}

fn base_of_json(s: &str) -> Bases {
    let v: Value = serde_json::from_str(s).unwrap_or_default();
    v.as_object()
        .map(|m| {
            m.iter()
                .map(|(id, b)| {
                    (
                        id.clone(),
                        Base {
                            ver: b[0].as_i64().unwrap_or(0),
                            hashes: b[1]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|h| h.as_str().map(str::to_owned))
                                        .collect()
                                })
                                .unwrap_or_default(),
                        },
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// OLD with each piece of IDS now at its text in TEXTS (newest first, the last [`BASE_KEEP`] kept), at the versions
/// in VERS; the pieces in HOLD (conflicted) keep their old base, and pieces not in IDS are dropped.
fn next_base(
    old: &Bases,
    ids: &[String],
    texts: &[String],
    vers: &HashMap<String, i64>,
    hold: &HashSet<String>,
) -> Bases {
    let mut out = Bases::new();
    for (id, text) in ids.iter().zip(texts) {
        let prev = old.get(id);
        if hold.contains(id) {
            if let Some(b) = prev {
                out.insert(id.clone(), b.clone());
            }
            continue;
        }
        let h = merge::digest_piece(text);
        let mut hashes = vec![h.clone()];
        hashes.extend(
            prev.map(|b| b.hashes.clone())
                .unwrap_or_default()
                .into_iter()
                .filter(|x| *x != h),
        );
        hashes.truncate(BASE_KEEP);
        out.insert(
            id.clone(),
            Base {
                ver: vers.get(id).copied().unwrap_or(0),
                hashes,
            },
        );
    }
    // a conflicted piece the file deleted keeps its base too
    for id in hold {
        if let (false, Some(b)) = (out.contains_key(id), old.get(id)) {
            out.insert(id.clone(), b.clone());
        }
    }
    out
}

impl Views {
    /// After each sync, the file's paragraph comments find their paragraphs again through R (set once).
    pub fn set_reanchor(&self, r: Reanchor) {
        crate::soft::done(self.reanchor.set(r).map_err(|_| "set twice"), "records");
    }

    /// The settings `records.adopt` is read from and written to (set once).
    pub fn bind_settings(&self, s: Arc<hattr::Settings>) {
        crate::soft::done(self.settings.set(s).map_err(|_| "set twice"), "records");
    }

    /// The file at PATH differs from what the hub last wrote or read there (false when it knows nothing of it yet).
    pub fn changed(&self, path: &Path) -> bool {
        let last = lock(&self.state).written.get(path).map(|w| w.0.clone());
        match (last, crate::fsio::read_to_string(path)) {
            (Some(h), Ok(t)) => view::digest(&t) != h,
            (Some(_), Err(_)) => true,
            (None, _) => false,
        }
    }

    fn gate(&self, path: &Path) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.state)
            .gates
            .entry(path.to_path_buf())
            .or_default()
            .clone()
    }

    /// The bases of the file at PATH: kept in memory, from the store after a restart (`kv`, `records-base:PATH`).
    async fn bases(&self, db: &CoordDb, path: &Path) -> Result<Bases, Error> {
        if let Some(b) = lock(&self.state).bases.get(path) {
            return Ok(b.clone());
        }
        let key = format!("records-base:{}", path.to_string_lossy());
        let (b, w) = db
            .read(move |c| {
                Ok((
                    kv_get(c, &key),
                    kv_get(c, &key.replacen("records-base:", "records-view:", 1)),
                ))
            })
            .await
            .map_err(fail)?;
        let b = b.map(|s| base_of_json(&s)).unwrap_or_default();
        let mut st = lock(&self.state);
        st.bases.insert(path.to_path_buf(), b.clone());
        if let Some(w) = w {
            st.written.entry(path.to_path_buf()).or_insert((w, 0.0));
        }
        Ok(b)
    }

    /// BASE (and HASH, the file's text now) kept for PATH, in memory and, when either changed, in the store.
    async fn keep(
        &self,
        db: &CoordDb,
        path: &Path,
        base: Bases,
        hash: String,
    ) -> Result<(), Error> {
        let (old_b, old_w) = {
            let st = lock(&self.state);
            (
                st.bases.get(path).cloned(),
                st.written.get(path).map(|w| w.0.clone()),
            )
        };
        let p = path.to_string_lossy();
        let mut pairs = Vec::new();
        if old_b.as_ref() != Some(&base) {
            pairs.push((format!("records-base:{p}"), Some(base_json(&base))));
        }
        if old_w.as_deref() != Some(hash.as_str()) {
            pairs.push((format!("records-view:{p}"), Some(hash.clone())));
        }
        {
            let mut st = lock(&self.state);
            st.bases.insert(path.to_path_buf(), base);
            st.written.insert(path.to_path_buf(), (hash, now()));
        }
        kv_put(db, pairs).await
    }

    #[cfg(test)]
    fn hook(&self) -> Option<BeforeWrite> {
        lock(&self.state).before_write.clone()
    }

    /// The file at PATH and its records merged, both ways (`docs/develop/records.md`, "Keeping files and records in
    /// step"): the file is read, parsed and merged piece by piece with the graph against the base; the graph takes
    /// the file's changes and the file the graph's, a piece both changed keeps the file's text and is flagged; the
    /// file is re-read just before the rename and the merge starts over when it changed ([`TRIES`] times, then
    /// `busy`).  Also how many graph changes it made, and the records it newly flagged.
    pub async fn sync(&self, db: &CoordDb, path: &Path) -> Result<(Flush, u64), Error> {
        let (f, acts, _) = self.sync_flagged(db, path).await?;
        Ok((f, acts))
    }

    /// [`Views::sync`], with the ids it newly flagged.  A plan and its ledger (`<plan>.ledger.md`) are two files that
    /// say one thing: whichever synced, the plan's tasks' `ledger` data is read from the ledger again.
    async fn sync_flagged(
        &self,
        db: &CoordDb,
        path: &Path,
    ) -> Result<(Flush, u64, Vec<String>), Error> {
        let r = self.sync_inner(db, path).await?;
        // the branches a ledger's branch counts as merged into (`work.integration-branches`; unbound: main or master)
        let branches = self.settings.get().map_or_else(
            || vec!["main".to_owned(), "master".to_owned()],
            |s| s.values_for(None).work_integration_branches,
        );
        ledger_marks(db, path, &branches).await?;
        board_plan_links(db, path).await?;
        plan_spec_links(db, path).await?;
        // the comment threads on the file's records find their paragraphs again; a failure leaves them where they were
        if let Some(reanchor) = self.reanchor.get()
            && let Err(e) = reanchor(db, path).await
        {
            tracing::warn!(path = %path.display(), "comments not re-anchored: {e}");
        }
        Ok(r)
    }

    async fn sync_inner(
        &self,
        db: &CoordDb,
        path: &Path,
    ) -> Result<(Flush, u64, Vec<String>), Error> {
        let gate = self.gate(path);
        let _held = gate.lock().await;
        // a file that grew past the limit is never read or rewritten; the next full import forgets it
        // and so is one that became git-ignored since it was adopted
        if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_RECORD_BYTES)
            || ignored_now(db, path).await?
        {
            return Ok((Flush::Unchanged, 0, Vec::new()));
        }
        // an adopted file is a view of its records: no merge, the watcher's rules (the file is the user's edit or the
        // hub's render), then the render
        if adopt::is_view(db, path).await.map_err(structure::wire_of)? {
            let digest = |p: &Path| {
                crate::fsio::read_to_string(p)
                    .ok()
                    .map(|t| view::digest(&t))
            };
            let was = digest(path);
            watch::on_view_changed(db, path)
                .await
                .map_err(structure::wire_of)?;
            return Ok(match digest(path) {
                Some(h) if Some(&h) != was.as_ref() => (Flush::Written(h), 0, Vec::new()),
                _ => (Flush::Unchanged, 0, Vec::new()),
            });
        }
        sync_bodies(db, path).await?;
        let Some(kind) = kind_in(&pieces(db, path).await?) else {
            return Ok((Flush::Unchanged, 0, Vec::new()));
        };
        let may_write = noticed(db, path).await?;
        let mut base = self.bases(db, path).await?;
        let mut acts = 0;
        let mut flagged: Vec<String> = Vec::new();
        for _ in 0..TRIES {
            // a missing file retires nothing: its records stay until the project forgets them
            let Ok(raw) = crate::fsio::read_to_string(path) else {
                return Ok((Flush::Unchanged, acts, flagged));
            };
            let live = pieces(db, path).await?;
            let ops = structure::ops_of(kind, path, &raw, &live).map_err(structure::wire_of)?;
            let lv: Vec<merge::Live> = live
                .iter()
                .map(|p| merge::Live {
                    id: p.id.clone(),
                    ver: p.ver,
                    body: p.body.clone(),
                    seq: p.seq().unwrap_or(0) as u32,
                })
                .collect();
            let m = merge::merge(&ops, &base, &lv);
            for id in &m.conflicts {
                let was = live
                    .iter()
                    .find(|p| p.id == *id)
                    .is_some_and(|p| !p.data["records"]["conflict"].is_null());
                if !was && !flagged.contains(id) {
                    flagged.push(id.clone());
                }
            }
            acts += structure::apply_merged(db, path, kind, &ops, &m, &live).await?;
            let vers: HashMap<String, i64> = pieces(db, path)
                .await?
                .into_iter()
                .map(|p| (p.id, p.ver))
                .collect();
            let hold: HashSet<String> = m.conflicts.iter().cloned().collect();
            let (ids, bodies): (Vec<String>, Vec<String>) =
                ops.iter().map(|o| (o.id.clone(), o.body.clone())).unzip();
            // what the file holds now, which the graph has taken
            let on_disk = next_base(&base, &ids, &bodies, &vers, &hold);
            if m.text == raw {
                self.keep(db, path, on_disk, view::digest(&raw)).await?;
                return Ok((Flush::Unchanged, acts, flagged));
            }
            if !may_write {
                self.keep(db, path, on_disk, view::digest(&raw)).await?;
                return Ok((Flush::Waiting, acts, flagged));
            }
            #[cfg(test)]
            if let Some(h) = self.hook() {
                h(path);
            }
            if crate::fsio::read_to_string(path).ok().as_deref() != Some(raw.as_str()) {
                base = on_disk;
                continue;
            }
            write_atomic(path, &m.text).map_err(|e| err(format!("{}: {e}", path.display())))?;
            let hash = view::digest(&m.text);
            let written = next_base(&base, &m.order, &m.parts, &vers, &hold);
            self.keep(db, path, written, hash.clone()).await?;
            return Ok((Flush::Written(hash), acts, flagged));
        }
        let h = crate::fsio::read_to_string(path)
            .map(|t| view::digest(&t))
            .unwrap_or_default();
        self.keep(db, path, base, h).await?;
        Ok((Flush::Busy, acts, flagged))
    }

    /// What a sync of PATH came to, as the events to send: the write, and the records it newly flagged.
    fn events_of(path: &Path, kind: RecordKind, f: &Flush, flagged: Vec<String>) -> Vec<ViewEvent> {
        let mut out = Vec::new();
        if let Flush::Written(hash) = f {
            out.push(ViewEvent::Written(ViewWritten {
                path: path.to_string_lossy().into_owned(),
                kind,
                hash: hash.clone(),
            }));
        }
        if !flagged.is_empty() {
            out.push(ViewEvent::Conflict(RecordsConflict {
                path: path.to_string_lossy().into_owned(),
                ids: flagged,
            }));
        }
        out
    }

    /// Every file the graph knows, synced now.
    pub async fn sync_all(&self, db: &CoordDb) -> Result<Vec<ViewEvent>, Error> {
        let mut events = Vec::new();
        for v in status_core(db, self, None).await?.views {
            let path = PathBuf::from(&v.path);
            let (f, _, flagged) = self.sync_flagged(db, &path).await?;
            events.extend(Self::events_of(&path, v.kind, &f, flagged));
        }
        Ok(events)
    }

    /// The file at PATH (or its records) changed: merge the two after [`DEBOUNCE`] of quiet.  EMIT hears each write.
    pub fn on_change(
        &self,
        db: CoordDb,
        path: PathBuf,
        emit: Arc<dyn Fn(ViewEvent) + Send + Sync>,
    ) {
        let me = self.clone();
        let p = path.clone();
        let h = crate::clock::spawn("records:debounce", async move {
            crate::clock::sleep(DEBOUNCE).await;
            let kind = kind_in(&pieces(&db, &p).await.unwrap_or_default());
            if let Ok((f, _, flagged)) = me.sync_flagged(&db, &p).await
                && let Some(k) = kind
            {
                for e in Self::events_of(&p, k, &f, flagged) {
                    emit(e);
                }
            }
        });
        if let Some(old) = lock(&self.state).timers.insert(path, h) {
            old.abort();
        }
    }
}

/// The first line of a `.superpowers/sdd/<plan>/progress.md` ledger names its plan: `# SDD ledger — plan: NAME`.
const SDD_FIRST: &str = "# SDD ledger — plan: ";

/// Whether PATH is `.../.superpowers/sdd/<name>/progress.md`.
fn is_sdd_progress(path: &Path) -> bool {
    if path.file_name().and_then(|n| n.to_str()) != Some("progress.md") {
        return false;
    }
    let parts: Vec<_> = path.components().map(|c| c.as_os_str()).collect();
    parts
        .windows(2)
        .any(|w| w[0] == ".superpowers" && w[1] == "sdd")
}

/// The plan file the sdd ledger LEDGER names on its first line: absolute, or relative to the ledger's folder or one of
/// its ancestors (the repository, or the nearest folder holding `docs/`: the first that exists), never to the scanning
/// process's folder.  None when it names none that exists.
fn sdd_plan_named_by(ledger: &Path) -> Option<PathBuf> {
    let text = crate::fsio::read_to_string(ledger).ok()?;
    let name = text.lines().next()?.strip_prefix(SDD_FIRST)?.trim();
    if name.is_empty() {
        return None;
    }
    let named = Path::new(name);
    if named.is_absolute() {
        return named.is_file().then(|| named.to_path_buf());
    }
    ledger
        .parent()?
        .ancestors()
        .map(|a| a.join(named))
        .find(|c| c.is_file())
}

/// The sdd ledger that names the plan PLAN: `.superpowers/sdd/*/progress.md` of the plan's folder or an ancestor.
fn sdd_ledger_of(plan: &Path) -> Option<PathBuf> {
    for a in plan.parent()?.ancestors() {
        let Ok(dirs) = std::fs::read_dir(a.join(".superpowers/sdd")) else {
            continue;
        };
        let mut found: Vec<PathBuf> = dirs
            .flatten()
            .map(|d| d.path().join("progress.md"))
            .filter(|p| p.is_file() && sdd_plan_named_by(p).as_deref() == Some(plan))
            .collect();
        found.sort();
        if let Some(l) = found.into_iter().next() {
            return Some(l);
        }
    }
    None
}

/// The tasks of plan PATH lose the `ledger` marks (and `range_stale`, `stale`) a ledger that is not there any more gave them.
async fn clear_ledger_marks(db: &CoordDb, path: &Path) -> Result<(), Error> {
    let marked: Vec<i64> = pieces(db, path)
        .await?
        .into_iter()
        .filter(|p| {
            p.role == "task"
                && ["ledger", "range_stale", "stale"]
                    .iter()
                    .any(|k| !p.data.get(*k).is_none_or(Value::is_null))
        })
        .map(|p| p.n)
        .collect();
    if marked.is_empty() {
        return Ok(());
    }
    db.write(meta(), move |tx| {
        for n in marked {
            entity::update(
                tx,
                n,
                None,
                Changes {
                    data_patch: Some(json!({"ledger": null, "range_stale": null, "stale": null})),
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// The plan file and its ledger when PATH is either (`X.md` and `X.ledger.md`, or a plan and the
/// `.superpowers/sdd/*/progress.md` that names it, or such a ledger).
fn plan_and_ledger(path: &Path) -> Option<(PathBuf, PathBuf)> {
    if is_sdd_progress(path) {
        return Some((sdd_plan_named_by(path)?, path.to_path_buf()));
    }
    let name = path.file_name()?.to_str()?;
    let beside = name.strip_suffix(".ledger.md").or_else(|| {
        let s = name.strip_suffix(".md")?;
        path.with_file_name(format!("{s}.ledger.md"))
            .is_file()
            .then_some(s)
    });
    match beside {
        Some(stem) => Some((
            path.with_file_name(format!("{stem}.md")),
            path.with_file_name(format!("{stem}.ledger.md")),
        )),
        None => Some((path.to_path_buf(), sdd_ledger_of(path)?)),
    }
}

/// What the plan's ledger says of each of its tasks, kept on the task as `data.ledger` (`done`, `commits` as written,
/// `ahead`: the ledger says done while the plan's steps are not all checked, and the file of the ledger).  A task the
/// ledger does not mark has none.  It is data beside the task, never its status: the status is the plan's steps, which
/// the sync writes back into the plan's text, and a ledger must not tick a plan's boxes.  The map reads both.
async fn ledger_marks(db: &CoordDb, path: &Path, branches: &[String]) -> Result<(), Error> {
    let Some((plan, ledger)) = plan_and_ledger(path) else {
        // a plan with no ledger now: what a ledger that went said of its tasks goes with it
        return clear_ledger_marks(db, path).await;
    };
    let marks = crate::fsio::read_to_string(&ledger)
        .map(|t| saga::ledger::done_marks(&t))
        .unwrap_or_default();
    let file = ledger.to_string_lossy().into_owned();
    let tasks: Vec<Piece> = pieces(db, &plan)
        .await?
        .into_iter()
        .filter(|p| p.role == "task")
        .collect();
    let mut changes: Vec<(i64, Value)> = Vec::new();
    for t in &tasks {
        let Some(number) = t.data["number"].as_str() else {
            continue;
        };
        let want = marks
            .iter()
            .find(|m| m.tasks.iter().any(|n| n == number))
            .map(|m| {
                let steps = t.data["steps"].as_array();
                let ticked = steps.is_some_and(|s| {
                    !s.is_empty() && s.iter().all(|x| x["done"].as_bool() == Some(true))
                });
                json!({"done": true, "commits": m.commits, "ahead": !ticked, "file": file})
            })
            .unwrap_or(Value::Null);
        let have = t.data.get("ledger").cloned().unwrap_or(Value::Null);
        if have != want {
            changes.push((t.n, want));
        }
    }
    if !changes.is_empty() {
        db.write(meta(), move |tx| {
            for (n, want) in changes {
                entity::update(
                    tx,
                    n,
                    None,
                    Changes {
                        data_patch: Some(json!({ "ledger": want })),
                        ..Default::default()
                    },
                )?;
            }
            Ok(())
        })
        .await
        .map_err(fail)?;
    }
    // a ledger in a linked git worktree gives its plan that branch, and whether it is merged (git changes on its own:
    // this is asked every time)
    ledger_branch(db, &plan, &ledger, &marks, &tasks, branches).await?;
    ledger_rulings(db, &plan, &ledger, &tasks).await?;
    // git is asked again only when the ledger or the plan's task numbers changed since the last time
    let stamp = {
        let text = crate::fsio::read_to_string(&ledger).unwrap_or_default();
        let ids: Vec<String> = tasks
            .iter()
            .map(|t| format!("{}:{}", t.n, t.data["number"].as_str().unwrap_or("")))
            .collect();
        view::digest(&format!("{text}\0{}", ids.join(",")))
    };
    let key = format!("ledger-commits:{file}");
    let k = key.clone();
    let seen = db.read(move |c| Ok(kv_get(c, &k))).await.map_err(fail)?;
    if seen.as_deref() != Some(stamp.as_str()) {
        ledger_commit_links(db, &plan, &ledger, &marks, &tasks, key, stamp).await?;
    }
    // the commits no branch reaches any more are gone and their tasks stale, whatever changed (git changes on its own)
    let tasks: Vec<Piece> = pieces(db, &plan)
        .await?
        .into_iter()
        .filter(|p| p.role == "task")
        .collect();
    commits_reachable(db, &tasks).await
}

/// The ledger's commits as links, and the other ledgers' again; the stamp is kept once git was asked.
async fn ledger_commit_links(
    db: &CoordDb,
    plan: &Path,
    ledger: &Path,
    marks: &[saga::ledger::DoneMark],
    tasks: &[Piece],
    key: String,
    stamp: String,
) -> Result<(), Error> {
    ledger_commits(db, plan, ledger, marks, tasks).await?;
    // a link has one source: when this ledger stopped naming a commit another ledger of the plan still names, that
    // ledger's link is made again (a commit two ledgers name stays when either goes)
    for other in other_ledgers(plan, ledger) {
        let text = crate::fsio::read_to_string(&other).unwrap_or_default();
        ledger_commits(db, plan, &other, &saga::ledger::done_marks(&text), tasks).await?;
    }
    kv_put(db, vec![(key, Some(stamp))]).await
}

/// The ledgers of PLAN other than LEDGER: the one beside it and the sdd one that names it.
fn other_ledgers(plan: &Path, ledger: &Path) -> Vec<PathBuf> {
    let name = plan.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let beside = name
        .strip_suffix(".md")
        .map(|s| plan.with_file_name(format!("{s}.ledger.md")));
    [beside.filter(|p| p.is_file()), sdd_ledger_of(plan)]
        .into_iter()
        .flatten()
        .filter(|p| p != ledger)
        .collect()
}

/// The spec a plan's `**Spec:** \`path\`` line names: the file `path` is, seen from the plan's folder or one of its
/// ancestors (the root, a repository, the folder holding `docs/`): the first that exists (`drgnx-work--resolve`).
fn plan_spec_of(plan: &Path) -> Option<PathBuf> {
    let text = crate::fsio::read_to_string(plan).ok()?;
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("**Spec:**"))?;
    let rest = line.split_once('`')?.1;
    let name = rest.split_once('`')?.0;
    let named = Path::new(name);
    // the file by its plain path (`a/../b` as `b`), so it is the record a scan finds; kept as named when a link before a
    // `..` makes the plain path another file
    let plain = |p: PathBuf| {
        let l = lexical(&p);
        match (l.canonicalize(), p.canonicalize()) {
            (Ok(a), Ok(b)) if a == b => l,
            _ => p,
        }
    };
    if named.is_absolute() {
        return named.is_file().then(|| plain(named.to_path_buf()));
    }
    plan.parent()?
        .ancestors()
        .map(|a| a.join(named))
        .find(|c| c.is_file())
        .map(plain)
}

/// A plan is `derives`-linked to its spec (plan head to spec head, source: the plan's file); a spec that is gone, or no
/// longer named, takes its link with it.  Nothing is written while the link is what the plan says.
async fn plan_spec_links(db: &CoordDb, path: &Path) -> Result<(), Error> {
    if !path.to_string_lossy().contains("/plans/")
        || plan_and_ledger(path).is_some_and(|(_, l)| l == path)
    {
        return Ok(());
    }
    let head = |ps: Vec<Piece>| ps.into_iter().find(|p| p.role == "head").map(|p| p.n);
    let Some(plan_n) = head(pieces(db, path).await?) else {
        return Ok(());
    };
    let spec_n = match plan_spec_of(path) {
        Some(spec) => head(pieces(db, &spec).await?),
        None => None,
    };
    let file = path.to_string_lossy().into_owned();
    let f2 = file.clone();
    let have: Vec<i64> = db
        .read(move |c| {
            let mut q = c.prepare(
                "select dst from link where src = ?1 and kind = 'derives' and source = ?2 and tx_to = ?3",
            )?;
            Ok(q.query_map((plan_n, &f2, urdr::graph::schema::SENTINEL), |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(fail)?;
    if have == spec_n.into_iter().collect::<Vec<_>>() {
        return Ok(());
    }
    db.write(meta(), move |tx| {
        for dst in &have {
            if Some(*dst) != spec_n {
                link::retire(tx, plan_n, "derives", *dst)?;
            }
        }
        if let Some(spec) = spec_n {
            link::add(
                tx,
                plan_n,
                "derives",
                spec,
                None,
                Origin::Parsed,
                Some(&file),
            )?;
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// The board (`*.org`) items whose `:PLAN_FILE:` names a plan the import holds are `parent_of`-linked from that plan's head
/// (the item as a child of its plan): the name is absolute, or relative to the nearest `:PROJECT_ROOT:` of the item or
/// a heading above it (none: no link).  A link whose property went (or whose plan is gone) is retired; nothing is written
/// while the links are what the board says (`drgnx-work--parse-board`).  A plan imported after its board is linked at the
/// board's next sync.
async fn board_plan_links(db: &CoordDb, path: &Path) -> Result<(), Error> {
    if path.extension().and_then(|e| e.to_str()) != Some("org") {
        return Ok(());
    }
    let Ok(text) = crate::fsio::read_to_string(path) else {
        return Ok(());
    };
    let doc = saga::org::parse(&text);
    let mut roots: Vec<(usize, Option<String>)> = Vec::new();
    let mut wants: Vec<(PathBuf, usize)> = Vec::new();
    for (i, item) in doc.items.iter().enumerate() {
        while roots.last().is_some_and(|(l, _)| *l >= item.level) {
            roots.pop();
        }
        let prop = |k: &str| {
            item.properties
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(k))
                .map(|(_, v)| v.clone())
        };
        roots.push((item.level, prop("PROJECT_ROOT")));
        let Some(name) = prop("PLAN_FILE") else {
            continue;
        };
        let named = Path::new(&name);
        let plan = if named.is_absolute() {
            named.to_path_buf()
        } else if let Some(root) = roots.iter().rev().find_map(|(_, r)| r.clone()) {
            PathBuf::from(root).join(named)
        } else {
            continue;
        };
        wants.push((plan, i));
    }
    let items: Vec<Piece> = pieces(db, path)
        .await?
        .into_iter()
        .filter(|p| p.role == "item")
        .collect();
    let mut want: Vec<(i64, i64)> = Vec::new();
    for (plan, i) in wants {
        let (Some(item), Some(head)) = (
            items.get(i),
            pieces(db, &plan)
                .await?
                .into_iter()
                .find(|p| p.role == "head"),
        ) else {
            continue;
        };
        want.push((head.n, item.n));
    }
    want.sort_unstable();
    want.dedup();
    let file = path.to_string_lossy().into_owned();
    let f2 = file.clone();
    let have: Vec<(i64, i64)> = db
        .read(move |c| {
            let mut q = c.prepare(
                "select src, dst from link where kind = 'parent_of' and source = ?1 and tx_to = ?2 order by src, dst",
            )?;
            let rows = q
                .query_map((&f2, urdr::graph::schema::SENTINEL), |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .map_err(fail)?;
    if have == want {
        return Ok(());
    }
    db.write(meta(), move |tx| {
        for (src, dst) in &want {
            if !have.contains(&(*src, *dst)) {
                link::add(
                    tx,
                    *src,
                    "parent_of",
                    *dst,
                    None,
                    Origin::Inferred,
                    Some(&file),
                )?;
            }
        }
        for (src, dst) in &have {
            if !want.contains(&(*src, *dst)) {
                link::retire(tx, *src, "parent_of", *dst)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// The commits that implement TASKS and that no branch, tag or HEAD reaches any more (rebased, squashed, amended, pruned)
/// are `gone` (`data.gone`), and a task is `stale` (`data.stale`) while one of its commits is gone or its ledger names a
/// range git has not (`data.range_stale`).  Two git calls per repository, asked every time (`drgnx-work--check-commits`).
async fn commits_reachable(db: &CoordDb, tasks: &[Piece]) -> Result<(), Error> {
    let ns: Vec<i64> = tasks.iter().map(|t| t.n).collect();
    if ns.is_empty() {
        return Ok(());
    }
    let ns2 = ns.clone();
    // (commit n, its task n, sha, repo, gone now)
    let rows: Vec<(i64, i64, String, String, bool)> = db
        .read(move |c| {
            let mut q = c.prepare(
                "select c.n, l.dst, coalesce(json_extract(c.data, '$.sha'), ''), coalesce(json_extract(c.data, '$.repo'), ''), \
                 coalesce(json_extract(c.data, '$.gone'), 0) from link l join entity c on c.n = l.src \
                 where l.kind = 'implements' and l.tx_to = ?1 and c.kind = 'commit' and c.retired_tx is null",
            )?;
            let all = q
                .query_map([urdr::graph::schema::SENTINEL], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? != 0))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(all.into_iter().filter(|r| ns2.contains(&r.1)).collect())
        })
        .await
        .map_err(fail)?;
    let probe = rows.clone();
    let gone: Vec<(i64, bool)> = crate::clock::blocking(move || {
        let mut out = Vec::new();
        let mut repos: Vec<String> = probe.iter().map(|r| r.3.clone()).collect();
        repos.sort();
        repos.dedup();
        for repo in repos {
            let dir = PathBuf::from(&repo);
            if repo.is_empty() || !dir.is_dir() {
                continue;
            }
            let shas: Vec<&str> = probe
                .iter()
                .filter(|r| r.3 == repo)
                .map(|r| r.2.as_str())
                .collect();
            let missing: Vec<String> = git_batch_missing(&dir, &shas);
            let present: Vec<&str> = shas
                .iter()
                .copied()
                .filter(|s| !missing.iter().any(|m| m == s))
                .collect();
            let mut args = vec!["rev-list"];
            args.extend(present.iter().copied());
            args.extend(["--not", "--all"]);
            let unreachable: Vec<String> = if present.is_empty() {
                Vec::new()
            } else {
                git_out(&dir, &args)
                    .map(|t| t.lines().map(str::to_owned).collect())
                    .unwrap_or_default()
            };
            for r in probe.iter().filter(|r| r.3 == repo) {
                let g = missing.contains(&r.2) || unreachable.contains(&r.2);
                out.push((r.0, g));
            }
        }
        out
    })
    .await
    .map_err(|e| err(format!("git: {e}")))?;
    let by_commit = gone;
    let flags: Vec<(i64, bool)> = rows.iter().map(|r| (r.0, r.4)).collect();
    let commit_moves = by_commit.iter().any(|(c, g)| {
        flags
            .iter()
            .find(|(n, _)| n == c)
            .is_some_and(|(_, was)| was != g)
    });
    let task_moves = tasks.iter().any(|t| {
        let range = t.data["range_stale"] == json!(true);
        let any_gone = rows.iter().filter(|r| r.1 == t.n).any(|r| {
            by_commit
                .iter()
                .find(|(c, _)| *c == r.0)
                .is_some_and(|(_, g)| *g)
        });
        (range || any_gone) != (t.data["stale"] == json!(true))
    });
    if !commit_moves && !task_moves {
        return Ok(());
    }
    db.write(meta(), move |tx| {
        for (cn, g) in &by_commit {
            let cur = entity::by_n(tx.sql(), *cn)?;
            let had = cur.as_ref().is_some_and(|c| c.data["gone"] == json!(true));
            if had != *g {
                entity::update(
                    tx,
                    *cn,
                    None,
                    Changes {
                        data_patch: Some(json!({"gone": g.then_some(true)})),
                        ..Default::default()
                    },
                )?;
            }
        }
        for t in &ns {
            let cur = entity::by_n(tx.sql(), *t)?;
            let range = cur
                .as_ref()
                .is_some_and(|c| c.data["range_stale"] == json!(true));
            let any_gone = rows.iter().filter(|r| r.1 == *t).any(|r| {
                by_commit
                    .iter()
                    .find(|(c, _)| *c == r.0)
                    .is_some_and(|(_, g)| *g)
            });
            let stale = range || any_gone;
            let had = cur.as_ref().is_some_and(|c| c.data["stale"] == json!(true));
            if had != stale {
                entity::update(
                    tx,
                    *t,
                    None,
                    Changes {
                        data_patch: Some(json!({"stale": stale.then_some(true)})),
                        ..Default::default()
                    },
                )?;
            }
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// The shas of SHAS that REPO does not have (`git cat-file --batch-check`).
fn git_batch_missing(repo: &Path, shas: &[&str]) -> Vec<String> {
    use std::io::Write;
    let Ok(mut child) = crate::proc::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "--batch-check"])
        .spawn(
            crate::proc::Io::Pipe,
            crate::proc::Io::Pipe,
            crate::proc::Io::Null,
        )
    else {
        return Vec::new();
    };
    if let Some(mut si) = child.stdin.take() {
        crate::soft::done(si.write_all(shas.join("\n").as_bytes()), "records");
        crate::soft::done(si.write_all(b"\n"), "records");
    }
    let Ok(out) = child.wait_with_output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let (sha, what) = (w.next()?, w.next()?);
            (what == "missing").then(|| sha.to_owned())
        })
        .collect()
}

/// A ledger's `Ruling:` lines (bare, or after `Task N...: `) as `ruling` entities, one for each line (id
/// `ruling:LEDGER#LINE`), each `parent_of` the task it names when the plan has it, else of the plan's head; a ruling
/// whose line went (or changed) is retired (`drgnx-work--parse-ledger`).  Read from the ledger every time: cheap.
async fn ledger_rulings(
    db: &CoordDb,
    plan: &Path,
    ledger: &Path,
    tasks: &[Piece],
) -> Result<(), Error> {
    let file = ledger.to_string_lossy().into_owned();
    let text = crate::fsio::read_to_string(ledger).unwrap_or_default();
    let re =
        regex::Regex::new(r"^(?:Task ([0-9]+)[^:]*: )?Ruling: (.*)$").expect("a fixed pattern");
    let wanted: Vec<(usize, Option<String>, String)> = text
        .lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let c = re.captures(l)?;
            Some((
                i + 1,
                c.get(1).map(|m| m.as_str().to_owned()),
                c[2].trim().to_owned(),
            ))
        })
        .collect();
    let head = pieces(db, plan)
        .await?
        .into_iter()
        .find(|p| p.role == "head")
        .map(|p| p.n);
    let by_number: Vec<(String, i64)> = tasks
        .iter()
        .filter_map(|t| Some((t.data["number"].as_str()?.to_owned(), t.n)))
        .collect();
    // what each wanted line comes to: its id, its title, its data (the parent's entity number is in it)
    let comes: Vec<(String, String, Value)> = wanted
        .iter()
        .filter_map(|(line, number, title)| {
            let parent = number
                .as_ref()
                .and_then(|n| by_number.iter().find(|(k, _)| k == n).map(|(_, n)| *n))
                .or(head)?;
            Some((
                format!("ruling:{file}#{line}"),
                title.clone(),
                json!({"ledger": file, "line": line, "parent": parent}),
            ))
        })
        .collect();
    // nothing to write when the live rulings of this ledger are what its lines come to
    let f2 = file.clone();
    let have: Vec<(String, String, Value)> = db
        .read(move |c| {
            let mut q = c.prepare(
                "select id, coalesce(title, ''), data from entity where kind = 'ruling' and retired_tx is null \
                 and json_extract(data, '$.ledger') = ?1 order by id",
            )?;
            let rows = q
                .query_map([&f2], |r| {
                    let data: String = r.get(2)?;
                    Ok((r.get(0)?, r.get(1)?, serde_json::from_str(&data).unwrap_or(Value::Null)))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .map_err(fail)?;
    let mut sorted = comes.clone();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    if sorted == have {
        return Ok(());
    }
    db.write(meta(), move |tx| {
        let mut keep: Vec<String> = Vec::new();
        for (line, number, title) in &wanted {
            let id = format!("ruling:{file}#{line}");
            keep.push(id.clone());
            let parent = number
                .as_ref()
                .and_then(|n| by_number.iter().find(|(k, _)| k == n).map(|(_, n)| *n))
                .or(head);
            let Some(parent) = parent else { continue };
            let data = json!({"ledger": file, "line": line, "parent": parent});
            let r = match entity::by_id(tx.sql(), &id)? {
                Some(r) => {
                    entity::unretire(tx, r.n)?;
                    if r.title.as_deref() != Some(title.as_str()) || r.data != data {
                        entity::update(
                            tx,
                            r.n,
                            None,
                            Changes {
                                title: Some(Some(title.clone())),
                                data_patch: Some(data),
                                ..Default::default()
                            },
                        )?;
                    }
                    r.n
                }
                None => {
                    entity::create(
                        tx,
                        EntityNew {
                            id,
                            kind: "ruling".into(),
                            project: None,
                            title: Some(title.clone()),
                            status: None,
                            body: None,
                            priority: None,
                            assignee: None,
                            data,
                            origin: Origin::Parsed,
                            source: Some(file.clone()),
                        },
                    )?
                    .n
                }
            };
            link::add(
                tx,
                parent,
                "parent_of",
                r,
                None,
                Origin::Inferred,
                Some(&file),
            )?;
        }
        // a ruling of this ledger no line makes now
        let gone: Vec<i64> = {
            let mut q = tx.sql().prepare(
                "select n, id from entity where kind = 'ruling' and retired_tx is null \
                 and json_extract(data, '$.ledger') = ?1",
            )?;
            q.query_map([&file], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|(_, id)| !keep.contains(id))
            .map(|(n, _)| n)
            .collect()
        };
        for n in gone {
            entity::retire(tx, n)?;
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// A ledger that lies in a linked git worktree gives its plan the worktree's branch: a `branch:COMMON:NAME` entity the plan
/// is `on_branch` of, and on the plan `data.git` (`branch`, `worktree` while its folder exists, `repo` the main checkout,
/// `merged`).  Merged: every task is done (its steps or its ledger) and the branch is in one of BRANCHES (the
/// integration branches), or no longer exists.
async fn ledger_branch(
    db: &CoordDb,
    plan: &Path,
    ledger: &Path,
    marks: &[saga::ledger::DoneMark],
    tasks: &[Piece],
    branches: &[String],
) -> Result<(), Error> {
    let dir = ledger.parent().unwrap_or(Path::new("/")).to_path_buf();
    let branches = branches.to_vec();
    let all_done = !tasks.is_empty()
        && tasks.iter().all(|t| {
            let number = t.data["number"].as_str().unwrap_or("");
            t.status.as_deref() == Some("done")
                || marks.iter().any(|m| m.tasks.iter().any(|n| n == number))
        });
    let facts = crate::clock::blocking(move || {
        let git_dir = git_out(&dir, &["rev-parse", "--absolute-git-dir"])?;
        let common = git_out(
            &dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let same =
            |a: &str, b: &str| std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok();
        if same(&git_dir, &common) {
            return None;
        }
        let top = git_out(&dir, &["rev-parse", "--show-toplevel"])?;
        let name = git_out(&dir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        let repo = main_repo(&dir)?;
        let targets: Vec<&String> = branches
            .iter()
            .filter(|m| {
                git_out(
                    &repo,
                    &["rev-parse", "--verify", "-q", &format!("refs/heads/{m}")],
                )
                .is_some()
            })
            .collect();
        let exists = git_out(
            &repo,
            &["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")],
        )
        .is_some();
        let merged = all_done
            && !targets.is_empty()
            && (!exists
                || targets
                    .iter()
                    .any(|m| git_out(&repo, &["merge-base", "--is-ancestor", &name, m]).is_some()));
        Some((common, top, name, repo, merged))
    })
    .await
    .map_err(|e| err(format!("git: {e}")))?;
    let Some((common, top, name, repo, merged)) = facts else {
        return Ok(());
    };
    let Some(head) = pieces(db, plan)
        .await?
        .into_iter()
        .find(|p| p.role == "head")
    else {
        return Ok(());
    };
    let worktree = Path::new(&top).is_dir().then(|| top.clone());
    let want = json!({
        "branch": name,
        "worktree": worktree,
        "repo": format!("{}/", repo.to_string_lossy().trim_end_matches('/')),
        "merged": merged,
    });
    let bid = format!("branch:{common}:{name}");
    let top2 = top.clone();
    db.write(meta(), move |tx| {
        let cur = entity::by_n(tx.sql(), head.n)?;
        if cur
            .as_ref()
            .is_some_and(|c| c.data.get("git") == Some(&want))
        {
            // facts unchanged: the link is there too
            if let Some(b) = entity::by_id(tx.sql(), &bid)? {
                link::add(
                    tx,
                    head.n,
                    "on_branch",
                    b.n,
                    None,
                    Origin::Inferred,
                    Some("branch"),
                )?;
            }
            return Ok(());
        }
        entity::update(
            tx,
            head.n,
            None,
            Changes {
                data_patch: Some(json!({ "git": want })),
                ..Default::default()
            },
        )?;
        let b = match entity::by_id(tx.sql(), &bid)? {
            Some(b) => {
                entity::unretire(tx, b.n)?;
                b.n
            }
            None => {
                entity::create(
                    tx,
                    EntityNew {
                        id: bid,
                        kind: "branch".into(),
                        project: cur.and_then(|c| c.project),
                        title: Some(name.clone()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data: json!({"repo": top2, "name": name}),
                        origin: Origin::Parsed,
                        source: Some("branch".into()),
                    },
                )?
                .n
            }
        };
        link::add(
            tx,
            head.n,
            "on_branch",
            b,
            None,
            Origin::Inferred,
            Some("branch"),
        )?;
        Ok(())
    })
    .await
    .map_err(fail)
}

/// A commit a ledger names: its full sha, its time and its subject.
struct GitCommit {
    sha: String,
    date: i64,
    subject: String,
}

/// What `git ARGS` prints in REPO, or none when it fails.
pub(crate) fn git_out(repo: &Path, args: &[&str]) -> Option<String> {
    let out = crate::proc::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The main checkout of the repository DIR is in (never a linked worktree, which may go).
fn main_repo(dir: &Path) -> Option<PathBuf> {
    let common = git_out(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = PathBuf::from(common);
    Some(if common.file_name().is_some_and(|n| n == ".git") {
        common.parent()?.to_path_buf()
    } else {
        common
    })
}

fn git_log(repo: &Path, args: &[&str]) -> Vec<GitCommit> {
    let mut a = vec!["log", "--format=%H%x09%ct%x09%s"];
    a.extend_from_slice(args);
    git_out(repo, &a)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, '\t');
            Some(GitCommit {
                sha: p.next()?.to_owned(),
                date: p.next()?.parse().ok()?,
                subject: p.next().unwrap_or("").to_owned(),
            })
        })
        .collect()
}

/// The commits a mark names (`A..B`: the commits after A up to B; one sha: that commit) in the first of REPOS that has
/// them: (the repo, the commits).  None when no repository has them (the range is stale).
fn resolve_commits(repos: &[PathBuf], named: &[String]) -> Option<(PathBuf, Vec<GitCommit>)> {
    repos.iter().find_map(|repo| {
        let has =
            |sha: &str| git_out(repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_some();
        match named {
            [a, b] if has(a) && has(b) => {
                Some((repo.clone(), git_log(repo, &[&format!("{a}..{b}")])))
            }
            [one] if has(one) => Some((repo.clone(), git_log(repo, &["-1", one]))),
            _ => None,
        }
    })
}

/// A ledger's commits as links: for each mark that names commits, the commits (entities `commit:SHA`) `implements` the
/// mark's first task, inferred, with the ledger as the link's source; a link this ledger made before and no mark makes now
/// is retired.  The range is read in the repository of the plan, so git runs here, in the hub.
async fn ledger_commits(
    db: &CoordDb,
    plan: &Path,
    ledger: &Path,
    marks: &[saga::ledger::DoneMark],
    tasks: &[Piece],
) -> Result<(), Error> {
    let source = ledger.to_string_lossy().into_owned();
    let dir = plan.parent().unwrap_or(Path::new("/")).to_path_buf();
    let wants: Vec<(i64, Vec<String>)> = marks
        .iter()
        .filter_map(|m| {
            let first = m.tasks.first()?;
            let t = tasks
                .iter()
                .find(|t| t.data["number"].as_str() == Some(first.as_str()))?;
            Some((t.n, m.commits.clone()))
        })
        .collect();
    let task_ns: Vec<i64> = tasks.iter().map(|t| t.n).collect();
    let resolved = crate::clock::blocking(move || {
        let repos: Vec<PathBuf> = main_repo(&dir).into_iter().collect();
        wants
            .into_iter()
            .map(|(n, named)| {
                let r = if named.is_empty() {
                    None
                } else {
                    resolve_commits(&repos, &named)
                };
                // a range or commit the ledger names that git does not have: the task is stale, never wrong
                let lost = !named.is_empty() && r.is_none();
                (n, r, lost)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| err(format!("git: {e}")))?;
    db.write(meta(), move |tx| {
        let mut keep: Vec<(i64, i64)> = Vec::new();
        for (task, found, lost) in resolved {
            let had = entity::by_n(tx.sql(), task)?
                .is_some_and(|t| t.data["range_stale"] == json!(true));
            if had != lost {
                entity::update(
                    tx,
                    task,
                    None,
                    Changes {
                        data_patch: Some(json!({"range_stale": lost.then_some(true)})),
                        ..Default::default()
                    },
                )?;
            }
            let Some((repo, commits)) = found else {
                continue;
            };
            let project = entity::by_n(tx.sql(), task)?.and_then(|t| t.project);
            let repo_s = format!("{}/", repo.to_string_lossy().trim_end_matches('/'));
            for c in commits {
                let id = format!("commit:{}", c.sha);
                let data = json!({"sha": c.sha, "date": c.date, "repo": repo_s, "path": repo_s});
                let n = match entity::by_id(tx.sql(), &id)? {
                    Some(cur) => {
                        entity::unretire(tx, cur.n)?;
                        cur.n
                    }
                    None => {
                        entity::create(
                            tx,
                            EntityNew {
                                id,
                                kind: "commit".into(),
                                project,
                                title: Some(c.subject.clone()),
                                status: None,
                                body: None,
                                priority: None,
                                assignee: None,
                                data,
                                origin: Origin::Parsed,
                                source: Some("commit".into()),
                            },
                        )?
                        .n
                    }
                };
                link::add(tx, n, "implements", task, None, Origin::Inferred, Some(&source))?;
                keep.push((n, task));
            }
        }
        // what this ledger linked before and no mark links now
        let old: Vec<(i64, i64)> = {
            let mut st = tx.sql().prepare(
                "select src, dst from link where kind = 'implements' and source = ?1 and tx_to = ?2",
            )?;
            st.query_map((source.as_str(), urdr::graph::schema::SENTINEL), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?
        };
        for (src, dst) in old {
            if task_ns.contains(&dst) && !keep.contains(&(src, dst)) {
                link::retire(tx, src, "implements", dst)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// The conflicted record ID: its file, its file text and the graph's version.
async fn conflict_of(db: &CoordDb, id: &str) -> Result<Conflict, Error> {
    let id = id.to_owned();
    let e = db
        .read(move |c| Ok(entity::by_id(c, &id)?))
        .await
        .map_err(fail)?
        .filter(|e| e.retired_tx.is_none() || !e.data["records"]["conflict"].is_null())
        .ok_or_else(|| err("no such record"))?;
    let c = &e.data["records"]["conflict"];
    if c.is_null() {
        return Err(err(format!("{} is not in conflict", e.id)));
    }
    Ok(Conflict {
        id: e.id.clone(),
        path: e.data["records"]["file"].as_str().unwrap_or("").to_owned(),
        file: c["file"].as_str().unwrap_or("").to_owned(),
        graph: e.body.clone().unwrap_or_default(),
        at: c["at"].as_f64().unwrap_or(0.0),
    })
}

/// Resolve the conflicted record ID: KEEP the file's text (it becomes the record's) or the graph's version (written
/// back into the file).  Then the file is synced.
pub async fn resolve_core(
    db: &CoordDb,
    views: &Views,
    id: &str,
    keep: Keep,
) -> Result<(Resolved, Vec<ViewEvent>), Error> {
    let c = conflict_of(db, id).await?;
    let path = PathBuf::from(&c.path);
    {
        let gate = views.gate(&path);
        let _held = gate.lock().await;
        let mut base = views.bases(db, &path).await?;
        let deleted = c.file.is_empty();
        let (rid, file_text) = (c.id.clone(), c.file.clone());
        db.write(meta(), move |tx| {
            let Some(e) = entity::by_id(tx.sql(), &rid)? else {
                return Ok(());
            };
            let clear = json!({"records": {"conflict": null}});
            match (keep, deleted) {
                (Keep::File, true) => {
                    entity::update(
                        tx,
                        e.n,
                        None,
                        Changes {
                            data_patch: Some(clear),
                            ..Default::default()
                        },
                    )?;
                    entity::retire(tx, e.n)?;
                }
                (Keep::File, false) => {
                    let st = status::status_of(
                        &e.kind,
                        e.data["records"]["role"].as_str().unwrap_or(""),
                        &file_text,
                    );
                    entity::update(
                        tx,
                        e.n,
                        None,
                        Changes {
                            body: Some(Some(file_text)),
                            status: st.map(Some),
                            data_patch: Some(clear),
                            ..Default::default()
                        },
                    )?;
                }
                (Keep::Graph, _) => {
                    entity::update(
                        tx,
                        e.n,
                        None,
                        Changes {
                            data_patch: Some(clear),
                            ..Default::default()
                        },
                    )?;
                }
            }
            Ok(())
        })
        .await
        .map_err(fail)?;
        // the base now says the file's text was seen: the file is unchanged since, so the side kept wins
        if deleted {
            base.remove(&c.id);
        } else {
            let b = base.entry(c.id.clone()).or_default();
            let h = merge::digest_piece(&c.file);
            b.hashes.retain(|x| *x != h);
            b.hashes.insert(0, h);
            b.hashes.truncate(BASE_KEEP);
        }
        let w = lock(&views.state)
            .written
            .get(&path)
            .map(|w| w.0.clone())
            .unwrap_or_default();
        views.keep(db, &path, base, w).await?;
    }
    let (f, _, flagged) = views.sync_flagged(db, &path).await?;
    let kind = kind_in(&pieces(db, &path).await?);
    let events = kind
        .map(|k| Views::events_of(&path, k, &f, flagged))
        .unwrap_or_default();
    Ok((
        Resolved {
            id: c.id,
            keep,
            path: c.path,
        },
        events,
    ))
}

/// The follower: after every write of the front's methods, [`DEBOUNCE`] of quiet, then every file is synced (a graph
/// change reaches its file, a hand edit its records), the editors hear of each write, and the decisions are rendered
/// as their views ([`render::render_decisions`]).
pub async fn follow(front: Arc<dyn Host>) {
    let signals = front.writer().signals.clone();
    // the views against their last renders first: an edit made while the hub was down is applied now
    if let Err(e) = watch::reconcile_all(&front.writer().db).await {
        tracing::warn!("records: views not reconciled at start: {}", e.message());
    }
    loop {
        signals.records.notified().await;
        loop {
            tokio::select! {
                () = signals.records.notified() => {}
                () = crate::clock::sleep(DEBOUNCE) => break,
            }
        }
        pass(&*front).await;
    }
}

/// The follower's pass after a quiet [`DEBOUNCE`]: every file synced (a record's change, a status among them, reaches
/// its view), the editors told of each write, and the decisions rendered as their views.
pub async fn pass(front: &dyn Host) {
    match front.records().sync_all(&front.writer().db).await {
        Ok(events) => {
            for e in events {
                let (name, body) = e.parts();
                front.broadcast(name, body);
            }
        }
        Err(e) => tracing::warn!("records: {}", e.message),
    }
    // the decisions' views (work tracking §5.8): a recorded or changed decision is a doc Hrafn indexes
    if let Err(e) = render::render_decisions(&front.writer().db).await {
        tracing::warn!("records: decisions not rendered: {}", e.message());
    }
}

/// How often the view watcher looks at the adopted views' files.
const VIEW_POLL: Duration = Duration::from_secs(2);

/// The view watcher, the caller of [`Views::on_change`] for adopted views: every [`VIEW_POLL`] each view file's size
/// and mtime, and a file that changed (or went) is synced after [`DEBOUNCE`] (the watcher's rules, `watch.rs`).  A poll
/// of a few dozen stats, so it needs no project watcher on the org folder (which would index it).
pub async fn watch_views(front: Arc<dyn Host>) {
    let mut seen: HashMap<PathBuf, Option<(u64, std::time::SystemTime)>> = HashMap::new();
    loop {
        crate::clock::sleep(VIEW_POLL).await;
        let db = front.writer().db.clone();
        let Ok(views) = adopt::views(&db).await else {
            continue;
        };
        for v in views {
            let now = std::fs::metadata(&v.path)
                .ok()
                .and_then(|m| Some((m.len(), m.modified().ok()?)));
            // a view seen for the first time is looked at too: it may have been edited since its adoption
            let changed = seen.get(&v.path) != Some(&now);
            seen.insert(v.path.clone(), now);
            if changed {
                let f = front.clone();
                let emit: Arc<dyn Fn(ViewEvent) + Send + Sync> = Arc::new(move |e: ViewEvent| {
                    let (name, body) = e.parts();
                    f.broadcast(name, body);
                });
                front.records().on_change(db.clone(), v.path, emit);
            }
        }
    }
}

/// A copy of the graph store (`work.db`) beside the backed-up files.
async fn backup_store(db: &CoordDb, dir: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(dir).map_err(|e| err(format!("backup: {e}")))?;
    let to = dir.join("work.db").to_string_lossy().into_owned();
    db.read(move |c| {
        c.execute("vacuum into ?1", [&to])?;
        Ok(())
    })
    .await
    .map_err(fail)
}

/// The adoption of ROOT's record files: on the first one the files and the graph store are backed up and the notice
/// goes out (EMIT) before anything is rewritten; files the graph does not have yet are imported (their text as the
/// records), the others merged ([`Views::sync`]).  A dry run reads and counts.
/// What an import tells and asks: who hears its events, and the deny-list that keeps the user's notes out.
#[derive(Clone, Copy)]
pub struct Ears<'a> {
    pub emit: &'a (dyn Fn(ViewEvent) + Send + Sync),
    pub deny: &'a DenyList,
}

/// Why a root inside `~/org` is refused.
pub const PERSONAL_NOTES_REFUSAL: &str =
    "the work tracker never reads a project inside ~/org (personal notes)";

#[allow(clippy::too_many_arguments)] // the plan's signature: ROOT, the kind filter, the one file, the flags
pub async fn import_core(
    db: &CoordDb,
    views: &Views,
    hub: &Path,
    root: &Path,
    only: Option<RecordKind>,
    one: Option<&Path>,
    dry: bool,
    ears: Ears<'_>,
) -> Result<ImportReport, Error> {
    let Ears { emit, deny } = ears;
    // the user's personal notes (`~/org`) are never read: the hard tier, whatever the user opted in; the one
    // exception is exactly `~/org/board.org`, which the product reads (`only: board` names it, nothing else of the root)
    let board_only =
        only == Some(RecordKind::Board) && deny.check(&root.join("board.org")) == Verdict::Board;
    if !board_only && let RootVerdict::Denied { .. } = deny.check_root(root) {
        return Err(err(PERSONAL_NOTES_REFUSAL));
    }
    // "not for this project": a root (or a folder of one) whose `records.adopt` is off adopts nothing
    if !adopt_on(views, root).await? {
        return Err(refuse(format!(
            "records.adopt is off for {} (records/forget-root); import with adopt: true to adopt it again",
            root.display()
        )));
    }
    // a file the hard tier denies (a spec a plan names inside `~/org`, even through a link) is never read; one the user
    // opted in (`personal-notes-allow.json`) is
    let ign = Ignore::load(root).map_err(err)?;
    let git = GitIgnore::load(root).map_err(err)?;
    let (mut found, mut skips) = discover(root, only, &ign, &git);
    // a folder below the root that was forgotten stays forgotten: nothing under it is adopted or listed as skipped
    let forgotten = forgotten_below(views, root).await?;
    found.retain(|f| !forgotten.iter().any(|g| f.path.starts_with(g)));
    skips.retain(|s| !forgotten.iter().any(|g| Path::new(&s.path).starts_with(g)));
    if let Some(one) = one {
        let shown = one.display();
        let (lex, root_lex) = (lexical(one), lexical(root));
        let under = lex.strip_prefix(&root_lex).is_ok()
            && canonical_beyond(&lex).starts_with(canonical_beyond(&root_lex));
        if !under {
            return Err(err(format!("{shown} is not under {}", root.display())));
        }
        let rel = lex.strip_prefix(&root_lex).unwrap_or(&lex);
        if ign.ignored(rel, false) {
            return Err(err(format!(
                "{shown} is ignored by {}",
                ignore::RECORDS_TOML
            )));
        }
        if let Some(s) = skips.iter().find(|s| Path::new(&s.path) == lex) {
            return Err(err(match s.why {
                SkipWhy::TooBig => format!("{shown} is over 2 MiB; records skip it"),
                SkipWhy::GitIgnored => format!("{shown} is git-ignored; records skip it"),
            }));
        }
        found.retain(|f| f.path == lex);
        if found.is_empty() {
            return Err(err(format!(
                "{shown} is not a record file (specs, plans, ledgers, decisions, DEFERRED.md, BUILD-BOARD.md)"
            )));
        }
    }
    found.retain(|f| {
        let v = deny.check(&f.path);
        v == Verdict::Allowed
            || v == Verdict::OptedIn
            || (board_only && f.kind == RecordKind::Board && v == Verdict::Board)
    });
    let mut fresh = Vec::new();
    for f in &found {
        if !noticed(db, &f.path).await? {
            fresh.push(f);
        }
    }
    // the first adoption of a file backs up (every call, a backup of everything: opening Work imports each time)
    let backup_dir = if dry || fresh.is_empty() {
        None
    } else {
        let dir = backup(hub, root, &found, now())?;
        if !fresh.is_empty() {
            backup_store(db, &dir).await?;
        }
        Some(dir)
    };
    // an adopted file is a view of its records: the walker reads it no more (the watcher takes the user's edits)
    let mut adopted = HashSet::new();
    for f in &found {
        if adopt::is_view(db, &f.path)
            .await
            .map_err(structure::wire_of)?
        {
            adopted.insert(f.path.clone());
        }
    }
    let mut files = Vec::new();
    for f in &found {
        let has = !pieces(db, &f.path).await?.is_empty();
        if adopted.contains(&f.path) {
            files.push(ImportedFile {
                path: f.path.to_string_lossy().into_owned(),
                kind: f.kind,
                entity: pieces(db, &f.path).await?.first().map(|p| p.id.clone()),
                entities: 0,
                ops: 0,
            });
        } else if dry || !has {
            let back = !noticed(db, &f.path).await?;
            files.push(import_one(db, f, dry, back, meta()).await?);
        } else {
            files.push(ImportedFile {
                path: f.path.to_string_lossy().into_owned(),
                kind: f.kind,
                entity: pieces(db, &f.path).await?.first().map(|p| p.id.clone()),
                entities: 0,
                ops: 0,
            });
        }
    }
    let warnings = status_warnings(&found);
    if dry {
        return Ok(ImportReport {
            dry_run: true,
            backup: None,
            files,
            warnings,
        });
    }
    if !fresh.is_empty() {
        emit(ViewEvent::Notice(RecordsNotice {
            root: root.to_string_lossy().into_owned(),
            files: fresh
                .iter()
                .map(|f| f.path.to_string_lossy().into_owned())
                .collect(),
            backup: backup_dir
                .as_ref()
                .map(|d| d.to_string_lossy().into_owned()),
        }));
        kv_put(
            db,
            fresh
                .iter()
                .map(|f| {
                    (
                        adopted_key(&f.path),
                        Some(root.to_string_lossy().into_owned()),
                    )
                })
                .collect(),
        )
        .await?;
    }
    for (f, row) in found.iter().zip(files.iter_mut()) {
        if adopted.contains(&f.path) {
            continue;
        }
        let (fl, acts, flagged) = views.sync_flagged(db, &f.path).await?;
        row.entities += acts;
        row.ops += acts;
        for e in Views::events_of(&f.path, f.kind, &fl, flagged) {
            emit(e);
        }
    }
    if only.is_none() && one.is_none() {
        let list = (!skips.is_empty()).then(|| json!(skips).to_string());
        kv_set(db, skipped_key(&lexical(root)), list).await?;
        forget_gone(db, root, &found, &skips).await?;
    }
    Ok(ImportReport {
        dry_run: false,
        backup: backup_dir.map(|d| d.to_string_lossy().into_owned()),
        files,
        warnings,
    })
}

/// A plan task's status line with a word that is no status: the file, the task and the word, so it is never silent.
fn status_warnings(found: &[Found]) -> Vec<String> {
    let mut out = Vec::new();
    for f in found.iter().filter(|f| f.kind == RecordKind::Plans) {
        let Ok(text) = crate::fsio::read_to_string(&f.path) else {
            continue;
        };
        for (task, word) in status::unknown_status_words(&text) {
            out.push(format!(
                "{}: task {task}: status line word {word:?} is no status; kept as text, the ticks decide",
                f.path.display()
            ));
        }
    }
    out
}

/// The files the graph knows, and where each stands.
pub async fn status_core(
    db: &CoordDb,
    views: &Views,
    only: Option<&Path>,
) -> Result<ViewsAnswer, Error> {
    let rows: Vec<(String, String)> = db
        .read(|c| {
            let mut st = c.prepare(
                "select id, data from entity where source like 'records:%' and retired_tx is null \
                 order by json_extract(data, '$.records.seq'), n",
            )?;
            Ok(st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(fail)?;
    let mut by_file: Vec<(PathBuf, RecordKind, String, Vec<String>)> = Vec::new();
    for (id, data) in rows {
        let d: Value = serde_json::from_str(&data).unwrap_or_default();
        let (Some(file), Some(kind)) = (
            d["records"]["file"].as_str(),
            d["records"]["kind"].as_str().and_then(kind_of),
        ) else {
            continue;
        };
        let path = PathBuf::from(file);
        if only.is_some_and(|o| o != path) {
            continue;
        }
        let conflicted = !d["records"]["conflict"].is_null();
        match by_file.iter_mut().find(|v| v.0 == path) {
            Some(v) => {
                if conflicted {
                    v.3.push(id);
                }
            }
            None => {
                let c = if conflicted {
                    vec![id.clone()]
                } else {
                    Vec::new()
                };
                by_file.push((path, kind, id, c));
            }
        }
    }
    let mut out = Vec::new();
    for (path, kind, entity, conflicts) in by_file {
        views.bases(db, &path).await?;
        let last = lock(&views.state).written.get(&path).cloned();
        out.push(ViewStatus {
            path: path.to_string_lossy().into_owned(),
            kind,
            entity,
            written: last.as_ref().map(|l| l.1).filter(|t| *t > 0.0),
            changed: last.is_some() && views.changed(&path),
            hash: last.map(|l| l.0),
            conflicts,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    // what the last full import of each root left out
    let lists: Vec<String> = db
        .read(|c| {
            let mut q = c.prepare("select value from kv where key like 'records-skipped:%'")?;
            Ok(q.query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(fail)?;
    let mut skipped: Vec<Skipped> = lists
        .iter()
        .flat_map(|l| serde_json::from_str::<Vec<Skipped>>(l).unwrap_or_default())
        .filter(|s| only.is_none_or(|o| Path::new(&s.path) == o))
        .collect();
    skipped.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(ViewsAnswer {
        views: out,
        skipped,
    })
}

fn hub_dir(f: &dyn Host) -> Result<PathBuf, Error> {
    f.dirs()
        .get()
        .map(|d| d.hub.clone())
        .ok_or_else(|| err("the graph store is not open"))
}

pub async fn import(f: &dyn Host, _: &Caller, p: ImportParams) -> Result<ImportReport, Error> {
    let hub = hub_dir(f)?;
    let dirs = f
        .dirs()
        .get()
        .ok_or_else(|| err("the graph store is not open"))?;
    let (home, config) = (dirs.home.clone(), dirs.config.clone());
    let deny = crate::clock::blocking(move || DenyList::load(&home, &config))
        .await
        .map_err(|e| err(format!("deny-list: {e}")))?;
    let emit = |e: ViewEvent| {
        let (name, body) = e.parts();
        f.broadcast(name, body);
    };
    if p.adopt == Some(true) {
        set_adopt(f.records(), Path::new(p.root.as_str()), true).await?;
    }
    import_core(
        &f.writer().db,
        f.records(),
        &hub,
        Path::new(p.root.as_str()),
        p.only,
        p.path.as_ref().map(|a| Path::new(a.as_str())),
        p.dry_run.unwrap_or(false),
        Ears {
            emit: &emit,
            deny: &deny,
        },
    )
    .await
}

/// `records/adopt`: the files adopted as views ([`adopt::adopt`]); a file the personal-notes rule denies is a problem,
/// never read.
pub async fn adopt_files(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::records::AdoptParams,
) -> Result<runstav::methods::records::AdoptReport, Error> {
    use runstav::methods::records::{AdoptProblem, AdoptReport as Report, AdoptedFile};
    let dirs = f
        .dirs()
        .get()
        .ok_or_else(|| err("the graph store is not open"))?;
    let (home, config) = (dirs.home.clone(), dirs.config.clone());
    let deny = crate::clock::blocking(move || DenyList::load(&home, &config))
        .await
        .map_err(|e| err(format!("deny-list: {e}")))?;
    let root = lexical(Path::new(p.root.as_str()));
    let mut problems = Vec::new();
    let mut paths = Vec::new();
    for a in &p.paths {
        let path = lexical(Path::new(a.as_str()));
        if matches!(deny.check(&path), Verdict::Allowed | Verdict::OptedIn) {
            paths.push(path);
        } else {
            problems.push(AdoptProblem {
                file: path.to_string_lossy().into_owned(),
                task: None,
                line: 1,
                message: PERSONAL_NOTES_REFUSAL.into(),
            });
        }
    }
    let dry = p.dry_run.unwrap_or(false);
    let r = adopt::adopt(
        &f.writer().db,
        &root,
        &paths,
        dry,
        p.ledgers.unwrap_or(false),
    )
    .await
    .map_err(structure::wire_of)?;
    problems.extend(r.problems.into_iter().map(|x| AdoptProblem {
        file: x.file,
        task: x.task,
        line: x.line,
        message: x.message,
    }));
    Ok(Report {
        dry_run: dry,
        adopted: r
            .adopted
            .into_iter()
            .map(|a| AdoptedFile {
                path: a.path.to_string_lossy().into_owned(),
                entity: a.entity,
                pieces: a.pieces,
            })
            .collect(),
        problems,
    })
}

/// `records/views`: every adopted view.
pub async fn adopted_views(
    f: &dyn Host,
    _: &Caller,
    _: runstav::methods::Empty,
) -> Result<runstav::methods::records::AdoptedViews, Error> {
    use runstav::methods::records::{AdoptedView, AdoptedViews};
    let vs = adopt::views(&f.writer().db)
        .await
        .map_err(structure::wire_of)?;
    Ok(AdoptedViews {
        views: vs
            .into_iter()
            .map(|v| AdoptedView {
                path: v.path.to_string_lossy().into_owned(),
                entity: v.entity,
                last_render: v.last_render,
            })
            .collect(),
    })
}

/// `records/claim`: the view files among PATHS claimed for [`watch::CLAIM_SECS`] (an edit event with `claim: true`,
/// as `report_edit` with `claim` writes one): the watcher does not apply the change it sees then.
pub async fn claim(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::records::ClaimParams,
) -> Result<runstav::methods::records::Claimed, Error> {
    let db = &f.writer().db;
    let mut rel = Vec::new();
    for a in &p.paths {
        let path = lexical(Path::new(a.as_str()));
        if adopt::is_view(db, &path)
            .await
            .map_err(structure::wire_of)?
        {
            rel.push(
                path.strip_prefix("/")
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    let views = rel.len() as u64;
    if !rel.is_empty() {
        let agent = p.agent.clone().unwrap_or_else(|| "a shell command".into());
        db.write(meta(), move |tx| {
            norn::write::event::event(
                tx,
                norn::write::event::Event {
                    at: crate::clock::wall_secs(),
                    agent: Some(agent),
                    job: None,
                    task: None,
                    kind: norn::write::event::EventKind::Edit,
                    summary: "claim".into(),
                    data: Some(json!({"root": "/", "paths": rel, "claim": true})),
                    turn: false,
                },
            )?;
            Ok(())
        })
        .await
        .map_err(fail)?;
    }
    Ok(runstav::methods::records::Claimed { views })
}

/// `records/edited`: files an outside agent's tool changed, as its hook reports them (work tracking §5.7).
/// The lane whose worktree holds the files (the deepest) gets `touched` links to them, and the hook's NOTE (a shell
/// command that changed source outside the tools) as a `rule` note; the edit event keeps the tool.  Files no lane holds
/// are in the event only.
pub async fn edited(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::records::EditedParams,
) -> Result<runstav::methods::records::Edited, Error> {
    let files: Vec<PathBuf> = p
        .paths
        .iter()
        .map(|a| lexical(Path::new(a.as_str())))
        .collect();
    let agent = p.agent.clone().unwrap_or_else(|| "a shell command".into());
    let (tool, note) = (
        p.tool.word(),
        p.note.as_ref().map(|n| n.as_str().to_owned()),
    );
    let (touched, noted) = f
        .writer()
        .db
        .write(meta(), move |tx| {
            let lane = match files.first() {
                Some(first) => norn::write::touched::lane_for(tx.sql(), None, first)?,
                None => None,
            };
            let (root, rel): (String, Vec<String>) = match lane
                .as_ref()
                .and_then(|l| l.data["worktree"].as_str().map(PathBuf::from))
            {
                Some(wt) => (
                    wt.to_string_lossy().into_owned(),
                    files
                        .iter()
                        .map(|f| {
                            f.strip_prefix(&wt)
                                .unwrap_or(f)
                                .to_string_lossy()
                                .into_owned()
                        })
                        .collect(),
                ),
                None => (
                    "/".into(),
                    files
                        .iter()
                        .map(|f| {
                            f.strip_prefix("/")
                                .unwrap_or(f)
                                .to_string_lossy()
                                .into_owned()
                        })
                        .collect(),
                ),
            };
            let n = rel.len();
            norn::write::event::event(
                tx,
                norn::write::event::Event {
                    at: crate::clock::wall_secs(),
                    agent: Some(agent),
                    job: None,
                    task: None,
                    kind: norn::write::event::EventKind::Edit,
                    summary: format!("{n} file{} ({tool})", if n == 1 { "" } else { "s" }),
                    data: Some(json!({"root": root, "paths": rel, "tool": tool})),
                    turn: false,
                },
            )?;
            let Some(lane) = lane else {
                return Ok((0, None));
            };
            let touched = norn::write::touched::record(tx, &lane, &files)?;
            let noted = match &note {
                Some(text) => norn::tracker::ops::add_note(tx, &lane, "rule", text)?,
                None => None,
            };
            Ok((touched as u64, noted))
        })
        .await
        .map_err(fail)?;
    Ok(runstav::methods::records::Edited { touched, noted })
}

pub async fn status(f: &dyn Host, _: &Caller, p: ByPath) -> Result<ViewsAnswer, Error> {
    // an edit is read when somebody looks
    for e in f.records().sync_all(&f.writer().db).await? {
        let (name, body) = e.parts();
        f.broadcast(name, body);
    }
    status_core(
        &f.writer().db,
        f.records(),
        p.path.as_ref().map(|a| Path::new(a.as_str())),
    )
    .await
}

/// "Not for this project": every record of a file under ROOT retired (with the links and rulings it made, and its
/// marks), and ROOT's `records.adopt` turned off; the files are never touched.
pub async fn forget_root_core(
    db: &CoordDb,
    views: &Views,
    root: &Path,
) -> Result<Forgotten, Error> {
    let root = lexical(root);
    // the files the graph holds records of under ROOT, and the ones adopted there
    let under = root.clone();
    let files: Vec<PathBuf> = db
        .read(move |c| {
            let mut out: Vec<String> = {
                let mut q = c.prepare(
                    "select distinct json_extract(data, '$.records.file') from entity \
                     where source like 'records:%' and retired_tx is null",
                )?;
                q.query_map([], |r| r.get::<_, Option<String>>(0))?
                    .filter_map(|r| r.transpose())
                    .collect::<Result<_, _>>()?
            };
            let mut q = c.prepare("select key from kv where key like 'records-adopted:%'")?;
            for k in q.query_map([], |r| r.get::<_, String>(0))? {
                if let Some(p) = k?.strip_prefix("records-adopted:") {
                    out.push(p.to_owned());
                }
            }
            out.sort();
            out.dedup();
            Ok(out
                .into_iter()
                .map(PathBuf::from)
                .filter(|p| p.starts_with(&under))
                .collect())
        })
        .await
        .map_err(fail)?;
    let mut pieces = 0;
    for f in &files {
        pieces += forget_file(db, f).await?;
    }
    {
        let mut st = lock(&views.state);
        for f in &files {
            st.bases.remove(f);
            st.written.remove(f);
            if let Some(t) = st.timers.remove(f) {
                t.abort();
            }
        }
    }
    set_adopt(views, &root, false).await?;
    kv_set(db, skipped_key(&root), None).await?;
    Ok(Forgotten {
        pieces,
        files: files.len() as u64,
    })
}

/// ROOT's `records.adopt` (the project-local file of its project): off after `records/forget-root`, on again by
/// `records/import {adopt: true}`.
pub async fn set_adopt(views: &Views, root: &Path, on: bool) -> Result<(), Error> {
    let Some(settings) = views.settings.get().cloned() else {
        return Err(refuse("the hub's settings are not bound to the records"));
    };
    let root = lexical(root);
    crate::clock::blocking(move || {
        settings.set_project_local_for_root(&root, "records.adopt", serde_json::json!(on))
    })
    .await
    .map_err(|e| err(format!("records.adopt: {e}")))?
    .map_err(|e| refuse(format!("records.adopt is not saved: {e}")))
}

pub async fn forget_root(
    f: &dyn Host,
    _: &Caller,
    p: ForgetRootParams,
) -> Result<Forgotten, Error> {
    forget_root_core(&f.writer().db, f.records(), Path::new(p.root.as_str())).await
}

pub async fn conflict(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::exec::ById,
) -> Result<Conflict, Error> {
    conflict_of(&f.writer().db, p.id.as_str()).await
}

pub async fn resolve(f: &dyn Host, _: &Caller, p: ResolveParams) -> Result<Resolved, Error> {
    let (r, events) = resolve_core(&f.writer().db, f.records(), p.id.as_str(), p.keep).await?;
    for e in events {
        let (name, body) = e.parts();
        f.broadcast(name, body);
    }
    Ok(r)
}

fn refuse(msg: impl ToString) -> Error {
    Error {
        code: ErrorCode::NotAllowed,
        message: msg.to_string(),
        path: None,
    }
}

/// The conflict tools' door into the records ([`crate::coord::Signals::records_tool`]).
pub fn install_tool(front: &Arc<dyn Host>) {
    let weak = Arc::downgrade(front);
    let door: crate::coord::RecordsTool = Arc::new(move |id, keep_file, session| {
        let weak = weak.clone();
        Box::pin(async move {
            let front = weak
                .upgrade()
                .ok_or_else(|| "the hub is stopping".to_string())?;
            tool_call(&front, id, keep_file, session)
                .await
                .map_err(|e| e.message)
        })
    });
    crate::soft::done(front.writer().signals.records_tool.set(door), "records");
}

/// `record_conflict_read` (KEEP_FILE none) and `record_conflict_resolve` of an agent: resolving needs the matrix's
/// `graph.change`.
async fn tool_call(
    f: &dyn Host,
    id: String,
    keep_file: Option<bool>,
    session: Option<String>,
) -> Result<String, Error> {
    use crate::matrix_gate::{ActionCtx, Gate};
    let db = &f.writer().db;
    // an agent reads and resolves the conflicts in its own project's files only; a session the hub does not hold (or
    // one outside any project) reaches none
    let scope = match session.as_deref() {
        Some(s) => crate::runner::effects::scope_of_session(f, s).await.ok(),
        None => None,
    }
    .unwrap_or(crate::runner::effects::Scope::Project {
        id: None,
        root: None,
        jobs: Vec::new(),
        sessions: Vec::new(),
    });
    let c = conflict_of(db, &id).await?;
    scope
        .allows_path(Path::new(&c.path))
        .map_err(|e| refuse(e.to_string()))?;
    let Some(keep_file) = keep_file else {
        return Ok(json!(c).to_string());
    };
    f.matrix().refresh(f);
    let gate = f.matrix().clone();
    // the session's own column; a caller the hub does not hold gets the worker column, the more restrictive of the two
    // that may change the graph
    let who = session
        .as_deref()
        .and_then(|s| f.agents().who(s))
        .unwrap_or(norn::matrix::Who {
            role: Some(runstav::methods::matrix::Role::Worker),
            agent: None,
            provider: None,
        });
    let ctx = ActionCtx {
        session,
        ..Default::default()
    };
    let verdict = db
        .write(meta(), move |tx| {
            gate.check(
                tx,
                &who,
                runstav::methods::matrix::Action::GraphChange,
                &ctx,
                now(),
            )
        })
        .await
        .map_err(fail)?;
    match verdict {
        Gate::Allow => {}
        Gate::Ask(card) => {
            return Err(refuse(format!(
                "the matrix asks the user first (card {card}); resolve again once it is settled"
            )));
        }
        Gate::Never(why) => return Err(refuse(why)),
    }
    // a field only the user sets stays the user's: an agent may keep the graph's version, not the file's
    if keep_file && merge::touches_user_only(&c.file) {
        return Err(refuse(
            "the file's text changes a field only the user may set; the user resolves it",
        ));
    }
    let keep = if keep_file { Keep::File } else { Keep::Graph };
    let (r, events) = resolve_core(db, f.records(), &id, keep).await?;
    for e in events {
        let (name, body) = e.parts();
        f.broadcast(name, body);
    }
    Ok(json!(r).to_string())
}

/// The records' fixture: an org folder of saga's fixture files, a work db and the views (for stjorn's tests and
/// ratatoskr's, which build a hub front).
#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    use super::*;

    pub const FILES: [(&str, &str); 5] = [
        (
            "docs/plans/drgnx/p.md",
            include_str!("../../saga/tests/fixtures/plan-h2.md"),
        ),
        (
            "docs/plans/drgnx/p.ledger.md",
            include_str!("../../saga/tests/fixtures/ledger-a.md"),
        ),
        (
            "DEFERRED.md",
            include_str!("../../saga/tests/fixtures/deferred-a.md"),
        ),
        (
            "BUILD-BOARD.md",
            include_str!("../../saga/tests/fixtures/board-a.md"),
        ),
        (
            "board.org",
            include_str!("../../saga/tests/fixtures/board-a.org"),
        ),
    ];

    pub struct Fix {
        pub _dir: tempfile::TempDir,
        pub root: PathBuf,
        pub hub: PathBuf,
        pub db: CoordDb,
        pub views: Views,
        pub deny: DenyList,
        /// The settings the views read `records.adopt` from, over `<dir>/config`.
        pub settings: Arc<hattr::Settings>,
        pub _store: urdr::Store,
    }

    pub fn fix() -> Fix {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("org");
        for (rel, text) in FILES {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            crate::fsio::write(p, text).unwrap();
        }
        let db = CoordDb::spawn(dir.path().join("work.db"));
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let (_store, runtime) = vitni::runtime_db::open(dir.path()).unwrap();
        let settings = Arc::new(hattr::Settings::new());
        settings.open(config.clone(), runtime);
        let views = Views::default();
        views.bind_settings(settings.clone());
        Fix {
            hub: dir.path().join("hub"),
            root,
            db,
            views,
            deny: DenyList::load(&dir.path().join("home"), &config),
            settings,
            _store,
            _dir: dir,
        }
    }

    impl Fix {
        pub async fn import(&self, only: Option<RecordKind>, dry: bool) -> ImportReport {
            self.import_heard(only, dry).await.0
        }
        pub async fn import_heard(
            &self,
            only: Option<RecordKind>,
            dry: bool,
        ) -> (ImportReport, Vec<ViewEvent>) {
            let heard = Arc::new(Mutex::new(Vec::new()));
            let h = heard.clone();
            let emit = move |e: ViewEvent| saman::lock(&h).push(e);
            let r = import_core(
                &self.db,
                &self.views,
                &self.hub,
                &self.root,
                only,
                None,
                dry,
                Ears {
                    emit: &emit,
                    deny: &self.deny,
                },
            )
            .await
            .unwrap();
            let heard = saman::lock(&heard).clone();
            (r, heard)
        }
        pub async fn sync(&self, p: &Path) -> Flush {
            self.views.sync(&self.db, p).await.unwrap().0
        }
        pub async fn count(&self, sql: &'static str) -> i64 {
            self.db
                .read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
                .await
                .unwrap()
        }
    }
}

#[cfg(test)]
pub mod tests;
