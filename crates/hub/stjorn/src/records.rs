//! Records (`docs/develop/records.md`): a project's record files read into the graph (the files and the store backed
//! up first, then `saga`'s graph operations with `Origin::Imported`, then the notice).  One regime per file: an
//! imported file is the truth and is read one way, never written by the hub ([`Mirrors::sync`]); an adopted file is a
//! mirror of its records, written from them and its hand edits applied through its row ([`mirror`]).  After each sync
//! the paragraph comments on the file's records find their paragraphs again (`work::comments::reanchor`).  The hub
//! never commits the files.

pub mod adopt;
pub mod disk;
mod door;
mod gitlog;
mod ignore;
pub mod memories;
pub mod mirror;
pub mod moves;
pub mod only;
mod paths;
pub mod process_gates;
pub mod read;
pub mod render;
pub mod runs;
pub mod structure;
pub mod worker;
pub mod write;

use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
pub(crate) use door::if_moved;
use door::{file_door, ledger_text};
pub(crate) use gitlog::git_out;
use gitlog::{main_repo, resolve_commits};
use ignore::{GitIgnore, Ignore};
use urdr::graph::entity::Home;
// the graph-side helpers live with the seam; `write` reaches them as `super::…`
use norn::deny::{DenyList, FileDoor, RootVerdict, SharedDeny, Verdict};
use norn::recorded::{self, Record};
use norn::store::CoordDb;
use runstav::methods::records::{
    ByPath, Conflict, ForgetRootParams, Forgotten, ImportParams, ImportReport, ImportedFile, Keep,
    RecordKind, RecordsNotice, ResolveParams, Resolved, STATUS_DEFAULT_LIMIT, STATUS_MAX_LIMIT,
    SkipWhy, Skipped, ViewStatus, Views as ViewsAnswer,
};
use runstav::page::{Multi, Page};
use runstav::wire::{Error, ErrorCode};
use saga::import::{self, AnyDoc, GraphOp};
use saga::{status, view};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use structure::{apply_acts, diff, link_structure};
use urdr::graph::entity::{self, Changes, Origin};
use urdr::graph::{Class, TxMeta};

/// The quiet time after the last write of the front's methods before the follower's pass.
pub const DEBOUNCE: Duration = Duration::from_millis(300);

/// A record file bigger than this is skipped and listed (by its size; it is never read).
pub const MAX_RECORD_BYTES: u64 = 2 * 1024 * 1024;

/// What a file's paragraph comments do after it synced: find their paragraphs again (`work::comments::reanchor`, above
/// this crate; the hub sets it once with [`Mirrors::set_reanchor`]).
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

/// The records' bindings: what an imported file's read runs after it, and the settings `records.adopt` lives in.  It
/// holds no file's state: an imported file is read from disk each time, a mirror's state is its row
/// ([`mirror`]).  Cheap to clone.
#[derive(Clone)]
pub struct Mirrors {
    reanchor: Arc<std::sync::OnceLock<Reanchor>>,
    /// The hub's settings, for `records.adopt` (the hub binds them once; unbound, every folder is adopted).
    settings: Arc<std::sync::OnceLock<Arc<hattr::Settings>>>,
    /// One imported file read at a time, in the order the reads came: two reads of one file never land out of order.
    /// Each read is one job of this owner ([`Mirrors::start`] starts it; before that a read is refused).
    read_queue: Arc<Reads>,
    /// The mirrors' queue and a test's hooks: every mirror move takes it ([`mirror`]).
    lane: Arc<mirror::MirrorLane>,
    /// The last hooked write of each file, for one that is sent again ([`Mirrors::hooked`]).
    hooked: Arc<std::sync::Mutex<BTreeMap<PathBuf, Hooked>>>,
}

/// A hooked write as it ended: the digest of what was sent, the digest of the file it left, and the outcome told. The
/// second digest is what keeps it true: a file that changed since makes the entry count for nothing.
pub(crate) type Hooked = (u64, u64, String);

impl Default for Mirrors {
    fn default() -> Mirrors {
        Mirrors {
            reanchor: Arc::default(),
            settings: Arc::default(),
            read_queue: Arc::new(Reads(saman::ordered::Ordered::new("records-reads"))),
            lane: Arc::default(),
            hooked: Arc::default(),
        }
    }
}

impl Mirrors {
    pub(crate) fn hooked(&self, path: &Path) -> Option<Hooked> {
        saman::lock(&self.hooked).get(path).cloned()
    }

    pub(crate) fn set_hooked(&self, path: PathBuf, write: Hooked) {
        saman::lock(&self.hooked).insert(path, write);
    }
}

/// The owner of the reads. The last handle of the bindings ends it by asking: its drop never waits.
struct Reads(saman::ordered::Ordered);

impl std::ops::Deref for Reads {
    type Target = saman::ordered::Ordered;
    fn deref(&self) -> &saman::ordered::Ordered {
        &self.0
    }
}

impl Drop for Reads {
    fn drop(&mut self) {
        self.0.stop();
    }
}

impl Mirrors {
    /// The owners of the reads and of the mirror moves started in TREE, on the runtime the caller runs in, before the
    /// first read or move.  DENY is the hub's one deny list, which every move asks.
    pub fn start(&self, tree: &saman::tree::Tree, deny: SharedDeny) {
        self.read_queue.start(tree);
        self.lane.start(tree, deny);
    }
}

fn now() -> f64 {
    crate::clock::wall_secs()
}

fn err(msg: impl ToString) -> Error {
    Error::new(ErrorCode::Internal, msg.to_string())
}

fn meta() -> TxMeta {
    TxMeta::new("hub", Class::System, "records")
}

/// F, a blocking step of an async caller, on a blocking thread with that thread's token; the class's refusal as the
/// wire's internal error.
async fn on_fs<R: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> R + Send + 'static,
) -> Result<R, Error> {
    crate::clock::blocking(f).await.map_err(err)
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

fn walk(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            walk(b, &p, out);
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
    fn limit(&self, b: &saman::Blocking, p: &Path) -> Option<SkipWhy> {
        if eitri::fs::metadata(b, p).is_ok_and(|m| m.len() > MAX_RECORD_BYTES) {
            return Some(SkipWhy::TooBig);
        }
        p.strip_prefix(self.root)
            .is_ok_and(|rel| self.git.ignored(b, rel, false))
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
    b2: &saman::Blocking,
    root: &Path,
    only: Option<RecordKind>,
    ign: &Ignore,
    git: &GitIgnore,
) -> (Vec<Found>, Vec<Skipped>) {
    let rules = Rules { root, ign, git };
    let mut out = Vec::new();
    let mut skips = Vec::new();
    let mut take = |p: PathBuf, kind: RecordKind, out: &mut Vec<Found>| match rules.limit(b2, &p) {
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
        walk(b2, &root.join(dir), &mut md);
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
        if eitri::fs::is_file(b2, &p)
            && (kind != RecordKind::Board || only == Some(RecordKind::Board))
        {
            take(p, kind, &mut out);
        }
    }
    // what the Lisp scan's walk met: plans, specs and ledgers anywhere under the root (see [`walk_scan`])
    let mut met = Vec::new();
    let mut met_skips = Vec::new();
    walk_scan(b2, &rules, root, 7, false, &mut met, &mut met_skips);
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
        if let Some(spec) = plan_spec_of(b2, &plan)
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
fn classify(b: &saman::Blocking, file: &Path, root: &Path) -> Option<RecordKind> {
    match candidate(file, root)? {
        RecordKind::Plans => {
            let text = eitri::fs::read_to_string(b, file).ok()?;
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
    b: &saman::Blocking,
    rules: &Rules<'_>,
    dir: &Path,
    depth: u32,
    ledgers_only: bool,
    out: &mut Vec<(PathBuf, RecordKind)>,
    skips: &mut Vec<Skipped>,
) {
    let root = rules.root;
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = eitri::fs::symlink_metadata(b, &p) else {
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
                    .is_ok_and(|rel| rules.git.ignored(b, rel, true));
            if depth > 0
                && !ignored
                && !SKIP.contains(&name.as_str())
                && !(name == "tmp" && in_claude)
            {
                let linked =
                    eitri::fs::symlink_metadata(b, p.join(".git")).is_ok_and(|m| m.is_file());
                walk_scan(b, rules, &p, depth - 1, ledgers_only || linked, out, skips);
            }
        } else if meta.is_file()
            && !rules.ignored(&p, false)
            && let Some(cand) = candidate(&p, root)
            && (!ledgers_only || cand == RecordKind::Ledgers)
        {
            if let Some(why) = rules.limit(b, &p) {
                skips.push(skipped(&p, why));
            } else if let Some(kind) = classify(b, &p, root) {
                out.push((p, kind));
            }
        }
    }
}

fn today(at: f64) -> String {
    let (y, m, d) = stund::civil_from_days((at / 86_400.0).floor() as i64);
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
fn canonical_beyond(b: &saman::Blocking, p: &Path) -> PathBuf {
    let mut head = p;
    let mut tail = Vec::new();
    loop {
        if let Ok(mut c) = eitri::fs::canonicalize(b, head) {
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
fn backup(
    b: &saman::Blocking,
    hub: &Path,
    root: &Path,
    found: &[Found],
    at: f64,
) -> Result<PathBuf, Error> {
    let base = hub.join("records-backup");
    let date = today(at);
    let mut dir = base.join(&date);
    let mut n = 1;
    while eitri::fs::present(b, &dir) {
        n += 1;
        dir = base.join(format!("{date}-{n}"));
    }
    let real_dir = canonical_beyond(b, &dir);
    let mut copies = Vec::new();
    for f in found {
        // a file outside the root (a spec a plan names elsewhere) goes under `outside/` by its absolute path: joined
        // as it is, the absolute path would replace the backup folder and the copy would empty the file onto itself
        let rel = match f.path.strip_prefix(root) {
            Ok(rel) => rel.to_path_buf(),
            Err(_) => Path::new("outside").join(f.path.strip_prefix("/").unwrap_or(&f.path)),
        };
        let to = lexical(&dir.join(&rel));
        let real_to = canonical_beyond(b, &to);
        let inside = to.starts_with(&dir) && to != dir && real_to.starts_with(&real_dir);
        let itself = to == lexical(&f.path)
            || eitri::fs::canonicalize(b, &f.path).is_ok_and(|real_from| real_from == real_to);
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
            eitri::fs::create_dir_all(b, parent).map_err(|e| err(format!("backup: {e}")))?;
        }
        eitri::fs::copy(b, from, &to)
            .map_err(|e| err(format!("backup of {}: {e}", rel.display())))?;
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
            d["owned"] = json!(owned_files(&t.files));
        }
        d["wave"] = json!(op.wave);
        if let Some(tier) = saga::record::tier_of_text(&op.body) {
            d["model_tier"] = json!(tier.word());
        }
    }
    if !op.mutations.is_empty() {
        d["mutations"] = json!(
            op.mutations
                .iter()
                .map(|m| json!({"m": m.m, "task": m.task, "mutation": m.mutation, "row": m.row}))
                .collect::<Vec<_>>()
        );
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
    let text = eitri::fs::read_to_string_async(&f.path)
        .await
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
                    recorded::unretire(tx, n)?;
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

    /// A plan task's number ([`number_of`](crate::runner::effects::number_of)).
    fn number(&self) -> Option<&str> {
        crate::runner::effects::number_of(&self.data, Some(&self.body))
    }
}

/// The live pieces of the file at PATH from the graph, in order.
async fn pieces(db: &CoordDb, path: &Path) -> Result<Vec<Piece>, Error> {
    let path = path.to_path_buf();
    db.read(move |c| Ok(pieces_in(c, &path)?))
        .await
        .map_err(fail)
}

/// [`pieces`] on CONN (a read, or a write transaction's connection).
fn pieces_in(conn: &urdr::Connection, path: &Path) -> Result<Vec<Piece>, urdr::SqliteError> {
    let key = import::source_key(path);
    let mut st = conn.prepare(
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
}

/// The kind of the file at PATH, from its pieces (none when the graph has none).
fn kind_in(ps: &[Piece]) -> Option<RecordKind> {
    ps.iter()
        .find_map(|p| p.data["records"]["kind"].as_str().and_then(kind_of))
}

pub use eitri::fs::write_atomic;

/// What the records tell the editors (a mirror's moves are `mirror-state`, the worker's).
#[derive(Debug, Clone, PartialEq)]
pub enum ViewEvent {
    Notice(RecordsNotice),
}

impl ViewEvent {
    /// The event's name and body, as broadcast.
    pub fn parts(&self) -> (&'static str, Value) {
        match self {
            ViewEvent::Notice(n) => (
                "records-notice",
                serde_json::to_value(n).unwrap_or_default(),
            ),
        }
    }
}

fn kv_get(c: &urdr::Connection, key: &str) -> Option<String> {
    c.query_row("select value from meta where key = ?1", [key], |r| r.get(0))
        .ok()
}

async fn kv_put(db: &CoordDb, pairs: Vec<(String, Option<String>)>) -> Result<(), Error> {
    if pairs.is_empty() {
        return Ok(());
    }
    db.write(meta(), move |tx| {
        for (k, v) in &pairs {
            match v {
                Some(v) => norn::write::meta::upsert(tx, k, v)?,
                None => norn::write::meta::delete(tx, k)?,
            }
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

/// The files the last full import of ROOT skipped (`[Skipped]` as JSON).
fn skipped_key(root: &Path) -> String {
    format!("records-skipped:{}", root.to_string_lossy())
}

/// Whether ROOT may be adopted: `records.adopt` is on for its project, and neither it nor a folder above it was
/// forgotten (the project-local files of the settings say so).
async fn adopt_on(mirrors: &Mirrors, root: &Path) -> Result<bool, Error> {
    let Some(settings) = mirrors.settings.get().cloned() else {
        return Ok(true);
    };
    let root = lexical(root);
    crate::clock::blocking(move |b| !settings.adopt_off(b, &root))
        .await
        .map_err(|e| err(format!("records.adopt: {e}")))
}

/// The folders below ROOT that were forgotten (`records.adopt` off): an import of ROOT leaves them alone.
async fn forgotten_below(mirrors: &Mirrors, root: &Path) -> Result<Vec<PathBuf>, Error> {
    let Some(settings) = mirrors.settings.get().cloned() else {
        return Ok(Vec::new());
    };
    let root = lexical(root);
    crate::clock::blocking(move |b| {
        settings
            .forgotten_roots(b)
            .into_iter()
            .filter(|f| f != &root && f.starts_with(&root))
            .collect()
    })
    .await
    .map_err(|e| err(format!("records.adopt: {e}")))
}

/// The records of the file at PATH retired, with the links and rulings it made (so it is read afresh if it comes back);
/// a mirror ends first (its row detached, the file left as it is).  How many of its pieces were live.
async fn forget_file(lane: &mirror::MirrorLane, db: &CoordDb, path: &Path) -> Result<u64, Error> {
    if mirror::head(db, path)
        .await
        .map_err(structure::wire_of)?
        .is_some()
    {
        mirror::forget(lane, db, path, mirror::DetachWhy::Forgot)
            .await
            .map_err(structure::wire_of)?;
    }
    let p = path.to_string_lossy().into_owned();
    let source = import::source_key(path);
    // the links the file made (a ledger's commits, a board's items) and the rulings it gave go with it
    db.write(meta(), move |tx| {
        Ok(recorded::forget_file(tx, &source, &p)?)
    })
    .await
    .map_err(fail)
}

/// Every file the graph holds live records of, sorted.
async fn record_files(db: &CoordDb) -> Result<Vec<PathBuf>, Error> {
    db.read(|c| {
        let mut q = c.prepare(
            "select distinct json_extract(data, '$.records.file') from entity \
             where source like 'records:%' and retired_tx is null order by 1",
        )?;
        let files = q
            .query_map([], |r| r.get::<_, Option<String>>(0))?
            .filter_map(|r| r.transpose())
            .collect::<Result<Vec<_>, _>>()?;
        Ok(files.into_iter().map(PathBuf::from).collect())
    })
    .await
    .map_err(fail)
}

/// The records of ROOT that went: a file the graph holds records of, under ROOT, that is not there now (deleted), or is
/// a plan, spec or ledger no longer found (a spec no plan names any more) has its entities retired, and is read again
/// if it comes back (`a-rescan-forgets-what-left`).  A file the import now skips (SKIPS: too big, git-ignored) goes
/// too, its text untouched; a mirror among them is detached for that reason first.  A deleted mirror is not forgotten
/// (its move renders it again).  The board and the other named files are never forgotten here otherwise.
async fn forget_gone(
    lane: &mirror::MirrorLane,
    db: &CoordDb,
    root: &Path,
    found: &[Found],
    skips: &[Skipped],
    deny: &Arc<DenyList>,
) -> Result<(), Error> {
    for path in record_files(db).await? {
        if !path.starts_with(root)
            || found.iter().any(|f| f.path == path)
            || file_door(deny, &path).await? == FileDoor::Waits
        {
            continue;
        }
        let p = path.to_string_lossy();
        let skip = skips.iter().find(|s| s.path == p);
        if mirror::head(db, &path)
            .await
            .map_err(structure::wire_of)?
            .is_some()
        {
            let Some(s) = skip else {
                continue;
            };
            let why = match s.why {
                SkipWhy::TooBig => mirror::DetachWhy::TooBig,
                SkipWhy::GitIgnored => mirror::DetachWhy::Ignored,
            };
            mirror::forget(lane, db, &path, why)
                .await
                .map_err(structure::wire_of)?;
        }
        let kind = kind_in(&pieces(db, &path).await?);
        let leaves = !eitri::fs::present_async(&path).await
            || skip.is_some()
            || matches!(
                kind,
                Some(RecordKind::Specs | RecordKind::Plans | RecordKind::Ledgers)
            );
        if !leaves {
            continue;
        }
        forget_file(lane, db, &path).await?;
        // the plan beside a ledger that went is read again
        let at = path.clone();
        if let Some((plan, ledger)) = on_fs(move |b| plan_and_ledger(b, &at)).await?
            && ledger == path
            && !eitri::fs::present_async(&path).await
        {
            clear_ledger_marks(db, &plan).await?;
        }
    }
    Ok(())
}

/// Whether the file at PATH is git-ignored now ([`ignore::git_ignored`], under a mirror's root when it has one).
async fn ignored_now(db: &CoordDb, path: &Path) -> Result<bool, Error> {
    let root = mirror::root_of(db, path)
        .await
        .map_err(structure::wire_of)?;
    let at = path.to_path_buf();
    on_fs(move |b| ignore::git_ignored(b, root.as_deref(), &at)).await
}

impl Mirrors {
    /// The lane every mirror move takes (its queue; a test's hooks).
    pub fn lane(&self) -> &mirror::MirrorLane {
        &self.lane
    }

    /// After each sync, the file's paragraph comments find their paragraphs again through R (set once).
    pub fn set_reanchor(&self, r: Reanchor) {
        annall::done(self.reanchor.set(r).map_err(|_| "set twice"), "records");
    }

    /// The settings `records.adopt` is read from and written to (set once).
    pub fn bind_settings(&self, s: Arc<hattr::Settings>) {
        annall::done(self.settings.set(s).map_err(|_| "set twice"), "records");
    }

    /// The imported file at PATH read into its records, one way (`docs/develop/records.md`, "Imported files"): the
    /// file is the truth, its text parsed and the graph made to hold it; the hub never writes it.  A mirror is not
    /// read here (its moves are [`mirror`]'s), nor a file past [`MAX_RECORD_BYTES`] or git-ignored now (the next full
    /// import forgets it).  A plan and its ledger (`<plan>.ledger.md`) are two files that say one thing: whichever was
    /// read, the plan's tasks' `ledger` data is read from the ledger again.  How many graph changes it made.  A file
    /// that DENY keeps out is not read, and changes nothing here: only [`norn::privacy::apply`] removes its records.
    pub async fn sync(&self, db: &CoordDb, path: &Path, deny: &SharedDeny) -> Result<u64, Error> {
        let looked = deny.look().await;
        let (was, list) = (looked.now(), looked.door());
        if file_door(&list, path).await? != FileDoor::Open {
            return Ok(0);
        }
        let acts = self.read_one(db, path).await?;
        ledger_marks(db, path, self.settings.get(), &list).await?;
        board_plan_links(db, path).await?;
        plan_spec_links(db, path).await?;
        if_moved(Some(self.lane()), db, deny, &was).await?;
        // the comment threads on the file's records find their paragraphs again; a failure leaves them where they were
        if let Some(reanchor) = self.reanchor.get()
            && let Err(e) = reanchor(db, path).await
        {
            tracing::warn!(path = %path.display(), "comments not re-anchored: {e}");
        }
        Ok(acts)
    }

    /// [`Mirrors::sync`]'s read of the file into its records, one read at a time.
    async fn read_one(&self, db: &CoordDb, path: &Path) -> Result<u64, Error> {
        let (db, path) = (db.clone(), path.to_path_buf());
        self.read_queue
            .run(async move { read_file(&db, &path).await })
            .await
            .map_err(err)?
    }
}

/// The read of the imported file at PATH into its records: a job of [`Mirrors`]' read owner.
async fn read_file(db: &CoordDb, path: &Path) -> Result<u64, Error> {
    {
        let at = path.to_path_buf();
        let too_big = crate::clock::blocking(move |b| {
            eitri::fs::metadata(b, &at).is_ok_and(|m| m.len() > MAX_RECORD_BYTES)
        })
        .await
        .map_err(err)?;
        if too_big
            || ignored_now(db, path).await?
            || mirror::head(db, path)
                .await
                .map_err(structure::wire_of)?
                .is_some()
        {
            return Ok(0);
        }
        let Some(kind) = kind_in(&pieces(db, path).await?) else {
            return Ok(0);
        };
        // a missing file retires nothing: its records stay until the project forgets them
        let Ok(raw) = eitri::fs::read_to_string_async(path).await else {
            return Ok(0);
        };
        let a = structure::apply_text_as(db, path, kind, &raw, meta())
            .await
            .map_err(structure::wire_of)?;
        Ok((a.created.len() + a.updated.len() + a.retired.len()) as u64)
    }
}

impl Mirrors {
    /// Every imported file the graph knows, read now. Background work: before each file it waits while work.db's disk is
    /// saturated (`urdr::pressure::calm`), so an import never adds to a disk that is behind.
    pub async fn sync_all(&self, db: &CoordDb, deny: &SharedDeny) -> Result<(), Error> {
        let mut pressure = db.graph_writer().map(|w| w.pressure_watch());
        for path in record_files(db).await? {
            if let Some(watch) = pressure.as_mut() {
                urdr::pressure::calm(watch).await;
            }
            self.sync(db, &path, deny).await?;
        }
        Ok(())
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
fn sdd_plan_named_by(b: &saman::Blocking, ledger: &Path) -> Option<PathBuf> {
    let text = eitri::fs::read_to_string(b, ledger).ok()?;
    let name = text.lines().next()?.strip_prefix(SDD_FIRST)?.trim();
    if name.is_empty() {
        return None;
    }
    let named = Path::new(name);
    if named.is_absolute() {
        return eitri::fs::is_file(b, named).then(|| named.to_path_buf());
    }
    ledger
        .parent()?
        .ancestors()
        .map(|a| a.join(named))
        .find(|c| eitri::fs::is_file(b, c))
}

/// The sdd ledger that names the plan PLAN: `.superpowers/sdd/*/progress.md` of the plan's folder or an ancestor.
fn sdd_ledger_of(b: &saman::Blocking, plan: &Path) -> Option<PathBuf> {
    for a in plan.parent()?.ancestors() {
        let Ok(dirs) = eitri::fs::read_dir(b, a.join(".superpowers/sdd")) else {
            continue;
        };
        let mut found: Vec<PathBuf> = dirs
            .flatten()
            .map(|d| d.path().join("progress.md"))
            .filter(|p| {
                eitri::fs::is_file(b, p) && sdd_plan_named_by(b, p).as_deref() == Some(plan)
            })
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
            recorded::mark(
                tx,
                n,
                json!({"ledger": null, "range_stale": null, "stale": null}),
            )?;
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// The plan file and its ledger when PATH is either (`X.md` and `X.ledger.md`, or a plan and the
/// `.superpowers/sdd/*/progress.md` that names it, or such a ledger).
fn plan_and_ledger(b: &saman::Blocking, path: &Path) -> Option<(PathBuf, PathBuf)> {
    if is_sdd_progress(path) {
        return Some((sdd_plan_named_by(b, path)?, path.to_path_buf()));
    }
    let name = path.file_name()?.to_str()?;
    let beside = name.strip_suffix(".ledger.md").or_else(|| {
        let s = name.strip_suffix(".md")?;
        eitri::fs::is_file(b, path.with_file_name(format!("{s}.ledger.md"))).then_some(s)
    });
    match beside {
        Some(stem) => Some((
            path.with_file_name(format!("{stem}.md")),
            path.with_file_name(format!("{stem}.ledger.md")),
        )),
        None => Some((path.to_path_buf(), sdd_ledger_of(b, path)?)),
    }
}

/// What the plan's ledger says of each of its tasks, kept on the task as `data.ledger` (`done`, `commits` as written,
/// `ahead`: the ledger says done while the plan's steps are not all checked, and the file of the ledger).  A task the
/// ledger does not mark has none.  It is data beside the task, never its status: the status is the plan's steps, which
/// the sync writes back into the plan's text, and a ledger must not tick a plan's boxes.  The map reads both.
async fn ledger_marks(
    db: &CoordDb,
    path: &Path,
    settings: Option<&Arc<hattr::Settings>>,
    deny: &Arc<DenyList>,
) -> Result<(), Error> {
    let at = path.to_path_buf();
    let Some((plan, ledger)) = on_fs(move |b| plan_and_ledger(b, &at)).await? else {
        // a plan with no ledger now: what a ledger that went said of its tasks goes with it
        return clear_ledger_marks(db, path).await;
    };
    let Some(text) = ledger_text(deny, &ledger).await? else {
        return Ok(());
    };
    let marks = saga::ledger::done_marks(&text);
    let file = ledger.to_string_lossy().into_owned();
    let tasks: Vec<Piece> = pieces(db, &plan)
        .await?
        .into_iter()
        .filter(|p| p.role == "task")
        .collect();
    let mut changes: Vec<(i64, Value)> = Vec::new();
    for t in &tasks {
        let Some(number) = t.number() else {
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
                recorded::mark(tx, n, json!({ "ledger": want }))?;
            }
            Ok(())
        })
        .await
        .map_err(fail)?;
    }
    // a ledger in a linked git worktree gives its plan that branch, and whether it is merged (git changes on its own:
    // this is asked every time)
    ledger_branch(db, &plan, &ledger, &marks, &tasks, settings).await?;
    ledger_rulings(db, &plan, &ledger, &text, &tasks).await?;
    // git is asked again only when the ledger or the plan's task numbers changed since the last time
    let stamp = {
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
        ledger_commit_links(db, &plan, &ledger, &marks, &tasks, deny).await?;
        // the stamp is kept once git was asked
        kv_put(db, vec![(key, Some(stamp))]).await?;
    }
    // the commits no branch reaches any more are gone and their tasks stale, whatever changed (git changes on its own)
    let tasks: Vec<Piece> = pieces(db, &plan)
        .await?
        .into_iter()
        .filter(|p| p.role == "task")
        .collect();
    commits_reachable(db, &tasks).await
}

/// The ledger's commits as links, and those of the plan's other ledgers again, when DENY lets them be read.
async fn ledger_commit_links(
    db: &CoordDb,
    plan: &Path,
    ledger: &Path,
    marks: &[saga::ledger::DoneMark],
    tasks: &[Piece],
    deny: &Arc<DenyList>,
) -> Result<(), Error> {
    ledger_commits(db, plan, ledger, marks, tasks).await?;
    // a link has one source: when this ledger stopped naming a commit another ledger of the plan still names, that
    // ledger's link is made again (a commit two ledgers name stays when either goes)
    let (p, l) = (plan.to_path_buf(), ledger.to_path_buf());
    for other in on_fs(move |b| other_ledgers(b, &p, &l)).await? {
        if let Some(text) = ledger_text(deny, &other).await? {
            ledger_commits(db, plan, &other, &saga::ledger::done_marks(&text), tasks).await?;
        }
    }
    Ok(())
}

/// The ledgers of PLAN other than LEDGER: the one beside it and the sdd one that names it.
fn other_ledgers(b: &saman::Blocking, plan: &Path, ledger: &Path) -> Vec<PathBuf> {
    let name = plan.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let beside = name
        .strip_suffix(".md")
        .map(|s| plan.with_file_name(format!("{s}.ledger.md")));
    [
        beside.filter(|p| eitri::fs::is_file(b, p)),
        sdd_ledger_of(b, plan),
    ]
    .into_iter()
    .flatten()
    .filter(|p| p != ledger)
    .collect()
}

/// The spec a plan's `**Spec:** \`path\`` line names: the file `path` is, seen from the plan's folder or one of its
/// ancestors (the root, a repository, the folder holding `docs/`): the first that exists (`drgnx-work--resolve`).
fn plan_spec_of(b2: &saman::Blocking, plan: &Path) -> Option<PathBuf> {
    let text = eitri::fs::read_to_string(b2, plan).ok()?;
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
        match (
            eitri::fs::canonicalize(b2, &l),
            eitri::fs::canonicalize(b2, &p),
        ) {
            (Ok(a), Ok(b)) if a == b => l,
            _ => p,
        }
    };
    if named.is_absolute() {
        return eitri::fs::is_file(b2, named).then(|| plain(named.to_path_buf()));
    }
    plan.parent()?
        .ancestors()
        .map(|a| a.join(named))
        .find(|c| eitri::fs::is_file(b2, c))
        .map(plain)
}

/// A plan is `derives`-linked to its spec (plan head to spec head, source: the plan's file); a spec that is gone, or no
/// longer named, takes its link with it.  Nothing is written while the link is what the plan says.
async fn plan_spec_links(db: &CoordDb, path: &Path) -> Result<(), Error> {
    if !path.to_string_lossy().contains("/plans/") {
        return Ok(());
    }
    // one hop to the files: whether PATH is a ledger, and the spec it names
    let at = path.to_path_buf();
    let (ledger, spec) = on_fs(move |b| {
        let ledger = plan_and_ledger(b, &at).is_some_and(|(_, l)| l == at);
        (ledger, plan_spec_of(b, &at))
    })
    .await?;
    if ledger {
        return Ok(());
    }
    let head = |ps: Vec<Piece>| ps.into_iter().find(|p| p.role == "head").map(|p| p.n);
    let Some(plan_n) = head(pieces(db, path).await?) else {
        return Ok(());
    };
    let spec_n = match spec {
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
                recorded::unlink(tx, plan_n, "derives", *dst)?;
            }
        }
        if let Some(spec) = spec_n {
            recorded::link(tx, plan_n, "derives", spec, Origin::Parsed, Some(&file))?;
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
    let Ok(text) = eitri::fs::read_to_string_async(path).await else {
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
                recorded::link(tx, *src, "parent_of", *dst, Origin::Inferred, Some(&file))?;
            }
        }
        for (src, dst) in &have {
            if !want.contains(&(*src, *dst)) {
                recorded::unlink(tx, *src, "parent_of", *dst)?;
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
    let gone: Vec<(i64, bool)> = crate::clock::blocking(move |b| {
        let mut out = Vec::new();
        let mut repos: Vec<String> = probe.iter().map(|r| r.3.clone()).collect();
        repos.sort();
        repos.dedup();
        for repo in repos {
            let dir = PathBuf::from(&repo);
            if repo.is_empty() || !eitri::fs::is_dir(b, &dir) {
                continue;
            }
            let shas: Vec<&str> = probe
                .iter()
                .filter(|r| r.3 == repo)
                .map(|r| r.2.as_str())
                .collect();
            let missing: Vec<String> = git_batch_missing(b, &dir, &shas);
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
                git_out(b, &dir, &args)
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
                recorded::mark(tx, *cn, json!({"gone": g.then_some(true)}))?;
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
                recorded::mark(tx, *t, json!({"stale": stale.then_some(true)}))?;
            }
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// The shas of SHAS that REPO does not have (`git cat-file --batch-check`).
fn git_batch_missing(b: &saman::Blocking, repo: &Path, shas: &[&str]) -> Vec<String> {
    use std::io::Write;
    let Ok(mut child) = crate::proc::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "--batch-check"])
        .spawn(
            b,
            crate::proc::Io::Pipe,
            crate::proc::Io::Pipe,
            crate::proc::Io::Null,
        )
    else {
        return Vec::new();
    };
    if let Some(mut si) = child.stdin.take() {
        annall::done(si.write_all(shas.join("\n").as_bytes()), "records");
        annall::done(si.write_all(b"\n"), "records");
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
/// whose line went (or changed) is retired (`drgnx-work--parse-ledger`).  TEXT is the ledger's ([`ledger_text`]).
async fn ledger_rulings(
    db: &CoordDb,
    plan: &Path,
    ledger: &Path,
    text: &str,
    tasks: &[Piece],
) -> Result<(), Error> {
    let file = ledger.to_string_lossy().into_owned();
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
        .filter_map(|t| Some((t.number()?.to_owned(), t.n)))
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
                    recorded::unretire(tx, r.n)?;
                    if r.title.as_deref() != Some(title.as_str()) || r.data != data {
                        recorded::amend(
                            tx,
                            r.n,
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
                    let home = entity::by_n(tx.sql(), parent)?
                        .map_or_else(|| norn::project::home_of_writer(tx), |p| Home::like(&p));
                    recorded::create(
                        tx,
                        Record {
                            id,
                            kind: "ruling".into(),
                            home,
                            title: Some(title.clone()),
                            status: None,
                            body: None,
                            data,
                            origin: Origin::Parsed,
                            source: Some(file.clone()),
                        },
                    )?
                    .n
                }
            };
            recorded::link(tx, parent, "parent_of", r, Origin::Inferred, Some(&file))?;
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
            recorded::retire(tx, n)?;
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// A ledger that lies in a linked git worktree gives its plan the worktree's branch: a `branch:COMMON:NAME` entity the plan
/// is `on_branch` of, and on the plan `data.git` (`branch`, `worktree` while its folder exists, `repo` the main checkout,
/// `merged`).  Merged: every task is done (its steps or its ledger) and the branch is in one of the integration branches
/// (`work.integration-branches` of the repository's project in SETTINGS; none bound: main and master), or no longer
/// exists.  A project whose settings cannot be read leaves what the plan says of its branch as it was: it is judged at the
/// next read, never by the branches of another project.
async fn ledger_branch(
    db: &CoordDb,
    plan: &Path,
    ledger: &Path,
    marks: &[saga::ledger::DoneMark],
    tasks: &[Piece],
    settings: Option<&Arc<hattr::Settings>>,
) -> Result<(), Error> {
    let dir = ledger.parent().unwrap_or(Path::new("/")).to_path_buf();
    let all_done = !tasks.is_empty()
        && tasks.iter().all(|t| {
            let number = t.number().unwrap_or("");
            t.status.as_deref() == Some("done")
                || marks.iter().any(|m| m.tasks.iter().any(|n| n == number))
        });
    let linked = crate::clock::blocking(move |b| {
        let git_dir = git_out(b, &dir, &["rev-parse", "--absolute-git-dir"])?;
        let common = git_out(
            b,
            &dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let same = |x: &str, y: &str| {
            eitri::fs::canonicalize(b, x).ok() == eitri::fs::canonicalize(b, y).ok()
        };
        if same(&git_dir, &common) {
            return None;
        }
        let top = git_out(b, &dir, &["rev-parse", "--show-toplevel"])?;
        let name = git_out(b, &dir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        let repo = main_repo(b, &dir)?;
        Some((common, top, name, repo))
    })
    .await
    .map_err(|e| err(format!("git: {e}")))?;
    let Some((common, top, name, repo)) = linked else {
        return Ok(());
    };
    let branches = match settings {
        None => vec!["main".to_owned(), "master".to_owned()],
        Some(s) => match s.integration_branches_in(&repo).await {
            Ok(branches) => branches,
            Err(e) => {
                tracing::warn!(plan = %plan.display(), "whether the plan's branch is merged is not known: {e}");
                return Ok(());
            }
        },
    };
    let (at, of) = (repo.clone(), name.clone());
    let merged = crate::clock::blocking(move |b| {
        let (repo, name) = (at, of);
        let targets: Vec<&String> = branches
            .iter()
            .filter(|m| {
                git_out(
                    b,
                    &repo,
                    &["rev-parse", "--verify", "-q", &format!("refs/heads/{m}")],
                )
                .is_some()
            })
            .collect();
        let exists = git_out(
            b,
            &repo,
            &["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")],
        )
        .is_some();
        all_done
            && !targets.is_empty()
            && (!exists
                || targets.iter().any(|m| {
                    git_out(b, &repo, &["merge-base", "--is-ancestor", &name, m]).is_some()
                }))
    })
    .await
    .map_err(|e| err(format!("git: {e}")))?;
    let Some(head) = pieces(db, plan)
        .await?
        .into_iter()
        .find(|p| p.role == "head")
    else {
        return Ok(());
    };
    let worktree = eitri::fs::is_dir_async(&Path::new(&top))
        .await
        .then(|| top.clone());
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
                recorded::link(
                    tx,
                    head.n,
                    "on_branch",
                    b.n,
                    Origin::Inferred,
                    Some("branch"),
                )?;
            }
            return Ok(());
        }
        recorded::mark(tx, head.n, json!({ "git": want }))?;
        let b = recorded::ensure(
            tx,
            Record {
                id: bid,
                kind: "branch".into(),
                home: cur.map_or_else(|| norn::project::home_of_writer(tx), |c| Home::like(&c)),
                title: Some(name.clone()),
                status: None,
                body: None,
                data: json!({"repo": top2, "name": name}),
                origin: Origin::Parsed,
                source: Some("branch".into()),
            },
        )?;
        recorded::link(tx, head.n, "on_branch", b, Origin::Inferred, Some("branch"))?;
        Ok(())
    })
    .await
    .map_err(fail)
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
            let t = tasks.iter().find(|t| t.number() == Some(first.as_str()))?;
            Some((t.n, m.commits.clone()))
        })
        .collect();
    let task_ns: Vec<i64> = tasks.iter().map(|t| t.n).collect();
    let resolved = crate::clock::blocking(move |b| {
        let repos: Vec<PathBuf> = main_repo(b, &dir).into_iter().collect();
        wants
            .into_iter()
            .map(|(n, named)| {
                let r = if named.is_empty() {
                    None
                } else {
                    resolve_commits(b, &repos, &named)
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
                recorded::mark(tx, task, json!({"range_stale": lost.then_some(true)}))?;
            }
            let Some((repo, commits)) = found else {
                continue;
            };
            let home = entity::by_n(tx.sql(), task)?
                .map_or_else(|| norn::project::home_of_writer(tx), |t| Home::like(&t));
            let repo_s = format!("{}/", repo.to_string_lossy().trim_end_matches('/'));
            for c in commits {
                let id = format!("commit:{}", c.sha);
                let data = json!({"sha": c.sha, "date": c.date, "repo": repo_s, "path": repo_s});
                let n = recorded::ensure(
                    tx,
                    Record {
                        id,
                        kind: "commit".into(),
                        home,
                        title: Some(c.subject.clone()),
                        status: None,
                        body: None,
                        data,
                        origin: Origin::Parsed,
                        source: Some("commit".into()),
                    },
                )?;
                recorded::link(tx, n, "implements", task, Origin::Inferred, Some(&source))?;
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
                recorded::unlink(tx, src, "implements", dst)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(fail)
}

/// The held mirror a record ID is a piece of: its file, the held bytes and the graph's text of the record.
async fn conflict_of(db: &CoordDb, id: &str) -> Result<Conflict, Error> {
    let id = id.to_owned();
    let e = db
        .read(move |c| Ok(entity::by_id(c, &id)?))
        .await
        .map_err(fail)?
        .filter(|e| e.retired_tx.is_none())
        .ok_or_else(|| err("no such record"))?;
    let path = e.data["records"]["file"].as_str().unwrap_or("").to_owned();
    let held = match mirror::state(db, Path::new(&path))
        .await
        .map_err(structure::wire_of)?
    {
        Some(mirror::State::Held { edit, .. }) => edit,
        _ => return Err(err(format!("{} is not in a held mirror", e.id))),
    };
    let bytes = mirror::edits(db, Path::new(&path))
        .await
        .map_err(structure::wire_of)?
        .into_iter()
        .find(|x| x.id == held)
        .ok_or_else(|| err(format!("{path}: the held edit is gone")))?;
    Ok(Conflict {
        id: e.id.clone(),
        path,
        file: bytes.text,
        graph: e.body.clone().unwrap_or_default(),
        at: bytes.at,
    })
}

/// Resolve the held mirror record ID is in: KEEP the file's bytes (applied as the user's: `mine`) or the graph's
/// records (the file rendered again from them, the bytes kept as a discarded edit).  The mirror's state after it.
pub async fn resolve_core(
    lane: &mirror::MirrorLane,
    db: &CoordDb,
    id: &str,
    keep: Keep,
) -> Result<(Resolved, mirror::State), Error> {
    let c = conflict_of(db, id).await?;
    let r = match keep {
        Keep::File => mirror::Resolution::Mine,
        Keep::Graph => mirror::Resolution::Record,
    };
    let s = mirror::resolve(lane, db, Path::new(&c.path), r)
        .await
        .map_err(structure::wire_of)?;
    Ok((
        Resolved {
            id: c.id,
            keep,
            path: c.path,
        },
        s,
    ))
}

/// The follower's pass, a quiet [`DEBOUNCE`] after the front's writes (the mirrors' task, `ratatoskr::records::watch`,
/// waits for it and runs it in order with the OS's events): every mirror told its records may have changed (a clean one is
/// rendered when they did; each move broadcast as `mirror-state`), and the decisions rendered as their mirrors.
pub async fn pass(front: &dyn Host) {
    let db = &front.writer().db;
    // the decisions' mirrors (work tracking §5.8): a recorded or changed decision is a doc Hrafn indexes
    if let Err(e) = render::render_decisions(front.records().lane(), db).await {
        tracing::warn!("records: decisions not rendered: {}", e.message());
    }
    // the memories' and the research's mirrors, and `MEMORY.md` (work tracking §5.12, §5.15)
    if let Err(e) = memories::render_all(front.records().lane(), db).await {
        tracing::warn!("records: memories not rendered: {}", e.message());
    }
    let live = match mirror::live(db).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("records: mirrors not read: {}", e.message());
            return;
        }
    };
    for path in live {
        match mirror::records_changed(front.records().lane(), db, &path).await {
            Ok(s) => front.broadcast("mirror-state", worker::state_body(&path, &s)),
            Err(e) => tracing::warn!(path = %path.display(), "records: {}", e.message()),
        }
    }
}

/// urdr's one checked copy of the graph store (`work.db`, by the name of the file in use) beside the backed-up files.
async fn backup_store(db: &CoordDb, dir: &Path) -> Result<(), Error> {
    let file = db.graph_writer().and_then(|w| w.path().file_name());
    let file = file.ok_or_else(|| err("backup: the graph store has no name".to_string()))?;
    let done = db.backup(dir.join(file)).await.error;
    done.map_or(Ok(()), |e| Err(err(format!("backup: {e}"))))
}

/// The import of ROOT's record files: when a file is new to the graph the files and the graph store are backed up and
/// the notice goes out (EMIT); files the graph does not have yet are imported (their text as the records), the others
/// read again one way ([`Mirrors::sync`]); a mirror is left to its moves.  A dry run reads and counts.
/// What an import tells and asks: who hears its events, and the deny-list that keeps the user's notes out.
#[derive(Clone, Copy)]
pub struct Ears<'a> {
    pub emit: &'a (dyn Fn(ViewEvent) + Send + Sync),
    pub deny: &'a SharedDeny,
}

/// Why a root inside `~/org` is refused.
pub const PERSONAL_NOTES_REFUSAL: &str =
    "the work tracker never reads a project inside ~/org (personal notes)";

/// What an import reads: ONLY one kind, ONE file of the root, or a DRY run that reads and counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pick<'a> {
    pub only: Option<RecordKind>,
    pub one: Option<&'a Path>,
    pub dry: bool,
    /// The rotation of the older backups after a new one (`disk.kinds.store-backup`); none: the built-in numbers.
    pub rotation: Option<urdr::graph::backup::Policy>,
}

pub async fn import_core(
    db: &CoordDb,
    mirrors: &Mirrors,
    hub: &Path,
    root: &Path,
    pick: Pick<'_>,
    ears: Ears<'_>,
) -> Result<ImportReport, Error> {
    let Ears { emit, deny: shared } = ears;
    let looked = shared.look().await;
    let (was, deny) = (looked.now(), looked.door());
    if let Some(why) = deny.closed() {
        return Err(refuse(why));
    }
    let Pick {
        only,
        one,
        dry,
        rotation,
    } = pick;
    // the user's personal notes (`~/org`) are never read: the hard tier, whatever the user opted in; the one
    // exception is exactly `~/org/board.org`, which the product reads (`only: board` names it, nothing else of the root)
    let (d, at) = (deny.clone(), root.to_path_buf());
    let (board_only, denied) = on_fs(move |b| {
        let board_only =
            only == Some(RecordKind::Board) && d.check(b, &at.join("board.org")) == Verdict::Board;
        let denied = !board_only && matches!(d.check_root(b, &at), RootVerdict::Denied { .. });
        (board_only, denied)
    })
    .await?;
    if denied {
        return Err(err(PERSONAL_NOTES_REFUSAL));
    }
    // "not for this project": a root (or a folder of one) whose `records.adopt` is off adopts nothing
    if !adopt_on(mirrors, root).await? {
        return Err(refuse(format!(
            "records.adopt is off for {} (records/forget-root); import with adopt: true to adopt it again",
            root.display()
        )));
    }
    // a file the hard tier denies (a spec a plan names inside `~/org`, even through a link) is never read; one the user
    // opted in (`personal-notes-allow.json`) is
    let at = root.to_path_buf();
    let (ign, mut found, mut skips) = on_fs(move |b| {
        let ign = Ignore::load(b, &at)?;
        let git = GitIgnore::load(b, &at)?;
        let (found, skips) = discover(b, &at, only, &ign, &git);
        Ok::<_, villa::Error>((ign, found, skips))
    })
    .await?
    .map_err(err)?;
    // a folder below the root that was forgotten stays forgotten: nothing under it is adopted or listed as skipped
    let forgotten = forgotten_below(mirrors, root).await?;
    found.retain(|f| !forgotten.iter().any(|g| f.path.starts_with(g)));
    skips.retain(|s| !forgotten.iter().any(|g| Path::new(&s.path).starts_with(g)));
    if let Some(one) = one {
        let shown = one.display();
        let (lex, root_lex) = (lexical(one), lexical(root));
        let under = lex.strip_prefix(&root_lex).is_ok() && {
            let (lex, root_lex) = (lex.clone(), root_lex.clone());
            on_fs(move |b| canonical_beyond(b, &lex).starts_with(canonical_beyond(b, &root_lex)))
                .await?
        };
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
    let (d, listed) = (deny.clone(), std::mem::take(&mut found));
    found = on_fs(move |b| {
        let mut listed = listed;
        listed.retain(|f| {
            let v = d.check(b, &f.path);
            v == Verdict::Allowed
                || v == Verdict::OptedIn
                || (board_only && f.kind == RecordKind::Board && v == Verdict::Board)
        });
        listed
    })
    .await?;
    // a file the graph holds no records of yet is new: the import backs up and tells of it
    let mut fresh = Vec::new();
    for f in &found {
        if pieces(db, &f.path).await?.is_empty() {
            fresh.push(f);
        }
    }
    // the first import of a file backs up (every call, a backup of everything: opening Work imports each time)
    let backup_dir = if dry || fresh.is_empty() {
        None
    } else {
        let (hub_dir, root_dir, files) = (
            hub.to_path_buf(),
            root.to_path_buf(),
            found
                .iter()
                .map(|f| Found {
                    path: f.path.clone(),
                    kind: f.kind,
                    parse: f.parse,
                })
                .collect::<Vec<_>>(),
        );
        let dir = on_fs(move |b| backup(b, &hub_dir, &root_dir, &files, now())).await??;
        // the older backups go by urdr's one policy (the newest days and Sundays stay), never by the disk engine
        let base = hub.join("records-backup");
        let rotation = rotation.unwrap_or_else(hattr::disk::builtin_backup_policy);
        let rotated = on_fs(move |b| urdr::graph::backup::rotate_dated(b, &base, rotation)).await?;
        if let Err(e) = rotated {
            tracing::warn!("backup: the older backups were not rotated: {e}");
        }
        if !fresh.is_empty() {
            backup_store(db, &dir).await?;
        }
        Some(dir)
    };
    // a mirror is written from its records: the walker reads it no more (the OS watch takes its edits)
    let mut adopted = HashSet::new();
    for f in &found {
        if adopt::is_mirror(db, &f.path)
            .await
            .map_err(structure::wire_of)?
        {
            adopted.insert(f.path.clone());
        }
    }
    let is_fresh = |p: &Path| fresh.iter().any(|f| f.path == p);
    let mut files = Vec::new();
    for f in &found {
        let held = pieces(db, &f.path).await?;
        // a mirror, or an imported file the graph holds already, is listed as it is (the one-way read below takes an
        // imported file's edits); a new file, or any file in a dry run, is imported
        if !adopted.contains(&f.path) && (dry || held.is_empty()) {
            files.push(import_one(db, f, dry, is_fresh(&f.path), meta()).await?);
        } else {
            files.push(ImportedFile {
                path: f.path.to_string_lossy().into_owned(),
                kind: f.kind,
                entity: held.first().map(|p| p.id.clone()),
                entities: 0,
                ops: 0,
            });
        }
    }
    let plans: Vec<PathBuf> = found
        .iter()
        .filter(|f| f.kind == RecordKind::Plans)
        .map(|f| f.path.clone())
        .collect();
    let warnings = on_fs(move |b| status_warnings(b, &plans)).await?;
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
    }
    for (f, row) in found.iter().zip(files.iter_mut()) {
        if adopted.contains(&f.path) {
            continue;
        }
        let acts = mirrors.sync(db, &f.path, shared).await?;
        row.entities += acts;
        row.ops += acts;
    }
    if_moved(Some(mirrors.lane()), db, shared, &was).await?;
    if only.is_none() && one.is_none() {
        let list = (!skips.is_empty()).then(|| json!(skips).to_string());
        kv_set(db, skipped_key(&lexical(root)), list).await?;
        forget_gone(mirrors.lane(), db, root, &found, &skips, &deny).await?;
    }
    Ok(ImportReport {
        dry_run: false,
        backup: backup_dir.map(|d| d.to_string_lossy().into_owned()),
        files,
        warnings,
    })
}

/// A plan task's status line with a word that is no status: the file, the task and the word, so it is never silent.
fn status_warnings(b: &saman::Blocking, plans: &[PathBuf]) -> Vec<String> {
    let mut out = Vec::new();
    for path in plans {
        let Ok(text) = eitri::fs::read_to_string(b, path) else {
            continue;
        };
        for (task, word) in status::unknown_status_words(&text) {
            out.push(format!(
                "{}: task {task}: status line word {word:?} is no status; kept as text, the ticks decide",
                path.display()
            ));
        }
    }
    out
}

/// The files the graph knows, and where each stands: an imported file by its bytes now, a mirror from its row (the
/// digest it was rendered at, whether the file differs from it, and its head when it is held).
pub async fn status_core(
    db: &CoordDb,
    _mirrors: &Mirrors,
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
    let mut by_file: Vec<(PathBuf, RecordKind, String)> = Vec::new();
    for (id, data) in rows {
        let d: Value = serde_json::from_str(&data).unwrap_or_default();
        let (Some(file), Some(kind)) = (
            d["records"]["file"].as_str(),
            d["records"]["kind"].as_str().and_then(kind_of),
        ) else {
            continue;
        };
        let path = PathBuf::from(file);
        if only.is_some_and(|o| o != path) || by_file.iter().any(|v| v.0 == path) {
            continue;
        }
        by_file.push((path, kind, id));
    }
    let mut out = Vec::new();
    for (path, kind, entity) in by_file {
        let now = eitri::fs::read_to_string_async(&path)
            .await
            .ok()
            .map(|t| view::digest(&t));
        let (hash, changed, conflicts) =
            match mirror::state(db, &path).await.map_err(structure::wire_of)? {
                Some(mirror::State::Clean { rendered, .. }) => {
                    let changed = now.as_ref() != Some(&rendered);
                    (Some(rendered), changed, Vec::new())
                }
                Some(mirror::State::Held { .. }) => (now, true, vec![entity.clone()]),
                Some(mirror::State::Detached { .. }) | None => (now, false, Vec::new()),
                Some(_) => (now, true, Vec::new()),
            };
        out.push(ViewStatus {
            path: path.to_string_lossy().into_owned(),
            kind,
            entity,
            written: None,
            changed,
            hash,
            conflicts,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    // what the last full import of each root left out
    let lists: Vec<String> = db
        .read(|c| {
            let mut q = c.prepare("select value from meta where key like 'records-skipped:%'")?;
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
        next: None,
        remaining: None,
    })
}

fn hub_dir(f: &dyn Host) -> Result<PathBuf, Error> {
    f.dirs()
        .get()
        .map(|d| d.hub.clone())
        .ok_or_else(|| err("the graph store is not open"))
}

/// The hub's one deny list, which every door asks.
fn deny_of(f: &dyn Host) -> Result<SharedDeny, Error> {
    f.tools()
        .graph()
        .map(|g| g.deny.clone())
        .ok_or_else(|| err("the graph store is not open"))
}

pub async fn import(f: &dyn Host, _: &Caller, p: ImportParams) -> Result<ImportReport, Error> {
    let hub = hub_dir(f)?;
    let deny = deny_of(f)?;
    // before the root's `records.adopt` is set, which [`import_core`]'s own refusal would come after
    if let Some(why) = deny.look().await.door().closed() {
        return Err(refuse(why));
    }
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
        Pick {
            only: p.only,
            one: p.path.as_ref().map(|a| Path::new(a.as_str())),
            dry: p.dry_run.unwrap_or(false),
            rotation: Some(crate::graph::backup_policy(f.settings())),
        },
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
    use runstav::methods::records::{AdoptProblem, AdoptReport as Report};
    let shared = deny_of(f)?;
    let looked = shared.look().await;
    let (was, deny) = (looked.now(), looked.door());
    let why = deny
        .closed()
        .unwrap_or_else(|| PERSONAL_NOTES_REFUSAL.into());
    let root = lexical(Path::new(p.root.as_str()));
    let asked: Vec<PathBuf> = p
        .paths
        .iter()
        .map(|a| lexical(Path::new(a.as_str())))
        .collect();
    let verdicts = crate::clock::blocking(move |b| {
        asked
            .into_iter()
            .map(|path| {
                let allowed = matches!(deny.check(b, &path), Verdict::Allowed | Verdict::OptedIn);
                (path, allowed)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| err(format!("deny-list: {e}")))?;
    let mut problems = Vec::new();
    let mut paths = Vec::new();
    for (path, allowed) in verdicts {
        if allowed {
            paths.push(path);
        } else {
            problems.push(AdoptProblem {
                file: path.to_string_lossy().into_owned(),
                task: None,
                line: 1,
                message: why.clone(),
            });
        }
    }
    let dry = p.dry_run.unwrap_or(false);
    let r = adopt::adopt(
        f.records().lane(),
        &f.writer().db,
        &root,
        &paths,
        dry,
        p.ledgers.unwrap_or(false),
    )
    .await;
    // also after an adoption that failed: it may have stored the records of a file before the list was another one
    if_moved(Some(f.records().lane()), &f.writer().db, &shared, &was).await?;
    let r = r.map_err(structure::wire_of)?;
    if !dry && !r.adopted.is_empty() {
        // new mirrors: the mirrors' task watches their folders from its next pass
        f.writer().signals.records.notify_one();
    }
    problems.extend(r.problems.into_iter().map(|x| AdoptProblem {
        file: x.file,
        task: x.task,
        line: x.line,
        message: x.message,
    }));
    Ok(Report {
        dry_run: dry,
        adopted: r.adopted.into_iter().map(Into::into).collect(),
        problems,
    })
}

/// PATH's mirror row as the wire shows it.
async fn mirror_row(
    db: &CoordDb,
    path: &Path,
    state: &mirror::State,
) -> Result<runstav::methods::records::MirrorRow, Error> {
    Ok(runstav::methods::records::MirrorRow {
        path: path.to_string_lossy().into_owned(),
        entity: mirror::head(db, path).await.map_err(structure::wire_of)?,
        state: state.word().into(),
        reason: state.reason().map(str::to_owned),
        last_render: match state {
            mirror::State::Clean { rendered, .. } => Some(rendered.clone()),
            _ => None,
        },
    })
}

/// `records/mirrors`: every mirror, from its row (its state, a held one's reason, its last render when clean).
pub async fn mirrors(
    f: &dyn Host,
    _: &Caller,
    _: runstav::methods::Empty,
) -> Result<runstav::methods::records::Mirrors, Error> {
    let db = &f.writer().db;
    let mut mirrors = Vec::new();
    for (path, state) in mirror::all(db).await.map_err(structure::wire_of)? {
        mirrors.push(mirror_row(db, &path, &state).await?);
    }
    Ok(runstav::methods::records::Mirrors { mirrors })
}

/// `records/saved`: the user saved the mirror files PATHS by hand (the editor's save): each change is seen as the
/// user's, through the mirrors' worker; the answer is each mirror's row after it.  A path that is no mirror is left
/// out.
pub async fn saved(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::records::SavedParams,
) -> Result<runstav::methods::records::Mirrors, Error> {
    let db = f.writer().db.clone();
    // the worker's moves are told once the saves are taken (the broadcast is the host's, the worker's emit is 'static)
    let told: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let w = worker::Worker::start(f.records().clone(), db.clone(), hub_dir(f)?, {
        let told = told.clone();
        Arc::new(move |name: &str, body| saman::lock(&told).push((name.to_owned(), body)))
    });
    let mut mirrors = Vec::new();
    for a in &p.paths {
        let path = lexical(Path::new(a.as_str()));
        if mirror::state(&db, &path)
            .await
            .map_err(structure::wire_of)?
            .is_none()
        {
            continue;
        }
        let s = w
            .send(
                &path,
                mirror::Event::FileSeen {
                    author: mirror::Author::User,
                },
            )
            .await
            .map_err(structure::wire_of)?;
        mirrors.push(mirror_row(&db, &path, &s).await?);
    }
    let heard = std::mem::take(&mut *saman::lock(&told));
    for (name, body) in heard {
        f.broadcast(&name, body);
    }
    Ok(runstav::methods::records::Mirrors { mirrors })
}

/// `records/claim`: AGENT's claim on the mirrors among PATHS, opened before its command runs (a `mirror_claim` row,
/// [`mirror::claim_open`]): a change seen while it is open is the agent's, and held.  It ends on the release, the
/// agent's session end or a hub restart, never by time.
pub async fn claim(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::records::ClaimParams,
) -> Result<runstav::methods::records::Claimed, Error> {
    let paths: Vec<PathBuf> = p
        .paths
        .iter()
        .map(|a| lexical(Path::new(a.as_str())))
        .collect();
    let agent = p.agent.clone().unwrap_or_else(|| "a shell command".into());
    let mirrors = mirror::claim_open(f.records().lane(), &f.writer().db, &agent, &paths)
        .await
        .map_err(structure::wire_of)?;
    Ok(runstav::methods::records::Claimed { mirrors })
}

/// `records/release`: AGENT's command on PATHS ended (the hook after it, [`mirror::claim_release`]): its claims end, and
/// a change it made that the hub has not seen yet is seen now, as the agent's.  No paths: the agent's session ended,
/// and every claim it still holds ends ([`mirror::claims_end`]).
pub async fn release(
    f: &dyn Host,
    _: &Caller,
    p: runstav::methods::records::ClaimParams,
) -> Result<runstav::methods::records::Claimed, Error> {
    let paths: Vec<PathBuf> = p
        .paths
        .iter()
        .map(|a| lexical(Path::new(a.as_str())))
        .collect();
    let agent = p.agent.clone().unwrap_or_else(|| "a shell command".into());
    let db = &f.writer().db;
    if paths.is_empty() {
        let mirrors = mirror::claims_end(f.records().lane(), db, &agent)
            .await
            .map_err(structure::wire_of)?;
        return Ok(runstav::methods::records::Claimed { mirrors });
    }
    let mirrors = mirror::claim_release(f.records().lane(), db, &agent, &paths)
        .await
        .map_err(structure::wire_of)?;
    // a change the release saw moved its mirror: every released mirror's state is told
    for p in &paths {
        if let Some(s) = mirror::state(db, p).await.map_err(structure::wire_of)? {
            f.broadcast("mirror-state", worker::state_body(p, &s));
        }
    }
    Ok(runstav::methods::records::Claimed { mirrors })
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
    let scope = format!(
        "records/status|{}",
        p.path.as_ref().map_or("", |a| a.as_str())
    );
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        STATUS_DEFAULT_LIMIT,
        STATUS_MAX_LIMIT,
        &scope,
    )?;
    let mut pager = Multi::new(&page, 2)?;
    // an imported file's edit is read when somebody looks
    f.records().sync_all(&f.writer().db, &deny_of(f)?).await?;
    let mut whole = status_core(
        &f.writer().db,
        f.records(),
        p.path.as_ref().map(|a| Path::new(a.as_str())),
    )
    .await?;
    // the views and the skipped files are pages of their own under the one cursor, each named by its place in its list
    whole.views = pager.take_indexed("views", std::mem::take(&mut whole.views))?;
    whole.skipped = pager.take_indexed("skipped", std::mem::take(&mut whole.skipped))?;
    let info = pager.finish(&scope);
    whole.next = info.next;
    whole.remaining = info.remaining;
    Ok(whole)
}

/// "Not for this project": every record of a file under ROOT retired (with the links and rulings it made), every
/// mirror there detached, and ROOT's `records.adopt` turned off; the files are never touched.
pub async fn forget_root_core(
    db: &CoordDb,
    mirrors: &Mirrors,
    root: &Path,
) -> Result<Forgotten, Error> {
    let root = lexical(root);
    // the files the graph holds records of under ROOT, and the mirrors there
    let mut files: Vec<PathBuf> = record_files(db).await?;
    files.extend(mirror::live(db).await.map_err(structure::wire_of)?);
    files.retain(|p| p.starts_with(&root));
    files.sort();
    files.dedup();
    let mut pieces = 0;
    for f in &files {
        pieces += forget_file(mirrors.lane(), db, f).await?;
    }
    set_adopt(mirrors, &root, false).await?;
    kv_set(db, skipped_key(&root), None).await?;
    Ok(Forgotten {
        pieces,
        files: files.len() as u64,
    })
}

/// ROOT's `records.adopt` (the project-local file of its project): off after `records/forget-root`, on again by
/// `records/import {adopt: true}`.
pub async fn set_adopt(mirrors: &Mirrors, root: &Path, on: bool) -> Result<(), Error> {
    let Some(settings) = mirrors.settings.get().cloned() else {
        return Err(refuse("the hub's settings are not bound to the records"));
    };
    let root = lexical(root);
    crate::clock::blocking(move |b| {
        settings.set_project_local_for_root(b, &root, "records.adopt", serde_json::json!(on))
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
    let (r, s) = resolve_core(f.records().lane(), &f.writer().db, p.id.as_str(), p.keep).await?;
    f.broadcast("mirror-state", worker::state_body(Path::new(&r.path), &s));
    Ok(r)
}

fn refuse(msg: impl ToString) -> Error {
    Error::new(ErrorCode::NotAllowed, msg.to_string())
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
    annall::done(front.writer().signals.records_tool.set(door), "records");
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
    // A bound outside agent (`ext:…`): its binding is read now (an id no bridge holds is refused), its scope is its
    // project's records, its column and caps are the outside ones.
    let (outside_scope, outside) = match session.as_deref().filter(|s| crate::outside::is_ext(s)) {
        Some(e) => {
            let caller = crate::dispatch::Caller {
                class: runstav::registry::Class::Agent,
                sid: Some(e.to_owned()),
                job: None,
                conn_id: 0,
            };
            let scope = crate::outside::scope_of(f, e).await?;
            let (who, base) = crate::outside::who_for(f, &caller).await?;
            (Some(scope), Some((who, base)))
        }
        None => (None, None),
    };
    let scope = match outside_scope {
        Some(scope) => scope,
        None => match session.as_deref() {
            Some(s) => crate::runner::effects::scope_of_session(f, s).await.ok(),
            None => None,
        }
        .unwrap_or(crate::runner::effects::Scope::Project {
            id: None,
            root: None,
            jobs: Vec::new(),
            sessions: Vec::new(),
        }),
    };
    let c = conflict_of(db, &id).await?;
    scope
        .allows_path(Path::new(&c.path))
        .map_err(|e| refuse(e.to_string()))?;
    read::refuse_kept(deny_of(f)?, Path::new(&c.path)).await?;
    let Some(keep_file) = keep_file else {
        return Ok(json!(c).to_string());
    };
    f.matrix().refresh(f);
    let gate = f.matrix().clone();
    // the session's own column; a caller the hub does not hold gets the worker column, the more restrictive of the two
    // that may change the graph
    let (who, ctx) = match outside {
        // the user's yes to its card lets exactly this resolve through, once
        Some((who, base)) => {
            let change = norn::grants::Change::of(
                "records/resolve",
                &id,
                &json!({"id": id, "keep_file": keep_file}),
            );
            (
                who,
                ActionCtx {
                    change: Some(change),
                    ..base
                },
            )
        }
        None => (
            session
                .as_deref()
                .and_then(|s| f.agents().who(s))
                .unwrap_or(norn::matrix::Who {
                    role: Some(runstav::methods::matrix::Role::Worker),
                    agent: None,
                    provider: None,
                }),
            ActionCtx {
                session,
                ..Default::default()
            },
        ),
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
    if keep_file && saga::user_only::touches_user_only(&c.file) {
        return Err(refuse(
            "the file's text changes a field only the user may set; the user resolves it",
        ));
    }
    let keep = if keep_file { Keep::File } else { Keep::Graph };
    let (r, s) = resolve_core(f.records().lane(), db, &id, keep).await?;
    f.broadcast("mirror-state", worker::state_body(Path::new(&r.path), &s));
    Ok(json!(r).to_string())
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixture;

#[cfg(test)]
mod births_tests;
#[cfg(test)]
pub mod tests;
