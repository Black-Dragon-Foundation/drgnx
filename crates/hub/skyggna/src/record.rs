//! Recorded runs (spec §19.2, D1): every session the hub starts is recorded against a snapshot of the files that ran.
//!
//! - **The launch snapshot.** Before the adapter starts, the project's files on disk are written as a tree into its
//!   shadow repository (the checkpoint machinery agent steps use, `timeline::snapshot`; content-addressed, so unchanged
//!   files cost nothing) and kept as `refs/drgnx/debug/<run>`. Buffers the editor said were modified and unsaved are
//!   marked "not what ran".
//! - **Stops** are captured from what the session already fetched (its threads, frames, the selected frame's scopes
//!   and their first page of variables), capped at [`CAPTURE_MAX`] a stop ([`capture`]).
//! - **Probe hits** ([`super::probes`]) come out of the adapter's `output` events, are thinned above the adapter's rate
//!   cap (not in forks) and go to the editors batched (`debug-probe-hits`, at most 20 a second).
//! - **Storage.** The bulk goes to the run file ([`super::runfile`], `<state>/debug/runs/<run>.drun`); the run itself
//!   is a [`RunMeta`] beside it (`<run>.json`) and an Urdr record of kind `debug_run` ([`RunSink`]).
//! - **Retention** ([`Records::prune`]): 14 days after its end, unless pinned or linked to an open task, and at most
//!   2 GB of run files per project (the oldest go first).
//!
//! Run files hold the program's values unredacted: they are the user's, read only through the user-class `debug/run*`
//! methods.

pub mod share;

use super::Sink;
use super::probes::{self, Probes, Rate};
use super::runfile::{self, Reader, RunFile};
pub use super::runfile::{Frame, RunHit, RunStop};
use super::runkey::{self, FileKey, SALT_LEN};
use super::session::{End, Op, Stop};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The largest capture of one stop, in bytes of JSON.
pub const CAPTURE_MAX: usize = 64 * 1024;
/// How often the batched hits go to the editors.
pub const HITS_EVERY: Duration = Duration::from_millis(50);
/// The largest file text `debug/run/stop` sends.
pub const SOURCE_MAX: usize = 4 * 1024 * 1024;

/// The hash of a resolved configuration (`launch::substitute`'s output, before `adapter_arguments`): xxh3 of its JSON
/// with object keys sorted at every level. A fork re-resolves the configuration and refuses on a different hash.
pub fn config_hash(v: &Value) -> String {
    let mut bytes = Vec::new();
    canonical(v, &mut bytes);
    format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&bytes))
}

/// V as compact JSON with object keys sorted (by their bytes), at every level.
fn canonical(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push(b'{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                annall::done(serde_json::to_writer(&mut *out, k), "serde_json::to_writer");
                out.push(b':');
                canonical(&m[k], out);
            }
            out.push(b'}');
        }
        Value::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                canonical(x, out);
            }
            out.push(b']');
        }
        _ => {
            annall::done(serde_json::to_writer(&mut *out, v), "serde_json::to_writer");
        }
    }
}

/// Where a run's launch snapshot is, as `timeline::snapshot::restore_into` takes it: the checkpoints folder, the
/// project (the shadow repository's worktree) and the tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSnapshot {
    pub checkpoints: PathBuf,
    pub source: PathBuf,
    pub tree: String,
}

/// A probe as the run had it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunProbe {
    pub id: String,
    pub path: String,
    pub line: u32,
    pub expr: String,
}

/// Everything a fork (D2) needs of a run.
#[derive(Clone, Debug, PartialEq)]
pub struct RunInfo {
    pub id: String,
    pub root: String,
    /// The `debug/start` parameters as the editor sent them, without the input answers.
    pub start: Value,
    pub config_hash: Option<String>,
    pub adapter_id: String,
    /// `launch` or `attach`.
    pub request: String,
    pub snapshot: Option<RunSnapshot>,
    /// The `PYTHONHASHSEED` the run had.
    pub hash_seed: Option<u32>,
    /// From the launch to the first stop.
    pub to_stop_ms: Option<u64>,
    pub stops: Vec<RunStop>,
    pub probes: Vec<RunProbe>,
    pub hits: Vec<RunHit>,
    /// A run someone sent ([`share`]): its program is theirs, so it is never run here (no forks).
    pub imported: bool,
}

/// The runs, by id.
pub trait Runs: Send + Sync {
    fn run(&self, b: &saman::Blocking, id: &str) -> Option<RunInfo>;
    /// What run ID recorded at its stop INDEX (the capture: frames, scopes), when it has that stop.
    fn capture(&self, _b: &saman::Blocking, _id: &str, _index: u64) -> Option<Value> {
        None
    }
}

/// A run: its record (`<run>.json`, and the Urdr record's data).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunMeta {
    pub id: String,
    /// Its number in the project ("Run 4").
    pub n: u64,
    pub root: String,
    pub session: String,
    pub name: String,
    pub adapter_id: String,
    pub request: String,
    #[serde(default)]
    pub config_hash: Option<String>,
    #[serde(default)]
    pub start: Value,
    #[serde(default)]
    pub snapshot: Option<RunSnapshot>,
    /// git HEAD at the launch.
    #[serde(default)]
    pub head: Option<String>,
    /// Files modified in the editor and unsaved at the launch: not what ran.
    #[serde(default)]
    pub unsaved: Vec<String>,
    #[serde(default)]
    pub hash_seed: Option<u32>,
    pub started: f64,
    #[serde(default)]
    pub ended: Option<f64>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub to_stop_ms: Option<u64>,
    #[serde(default)]
    pub stops: u64,
    #[serde(default)]
    pub hits: u64,
    /// Hits over the rate cap, not kept.
    #[serde(default)]
    pub thinned: u64,
    /// Hits dropped to stay under the file's cap.
    #[serde(default)]
    pub dropped: u64,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub probes: Vec<RunProbe>,
    /// The adapter stops, evaluates and resumes at every hit (delve, lldb-dap): the lane says so.
    #[serde(default)]
    pub stops_to_probe: bool,
    /// A fork's run (no thinning).
    #[serde(default)]
    pub fork: bool,
    #[serde(default)]
    pub size: u64,
    /// A run someone sent ([`share`]): read-only here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported: Option<Imported>,
}

/// When a sent run was added, and its number where it was recorded.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Imported {
    pub at: f64,
    pub n: u64,
}

/// Where a run's record goes besides its file: the Urdr record (kind `debug_run`).
pub trait RunSink: Send + Sync {
    fn put(&self, meta: &RunMeta);
    fn gone(&self, _id: &str) {}
}

/// No record outside the runs folder.
pub struct NoRecords;

impl RunSink for NoRecords {
    fn put(&self, _: &RunMeta) {}
}

/// What a launch adds to its run.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    pub config_hash: Option<String>,
    /// `debug/start`'s parameters, without the input answers.
    pub start: Value,
    pub unsaved: Vec<String>,
    /// A fork's run: no thinning.
    pub fork: bool,
    /// The `PYTHONHASHSEED` to use (a fork's, the run's it replays); none: the hub picks one.
    pub hash_seed: Option<u32>,
    /// The task the run is for (an agent working in the project): its run is kept while the task is open.
    pub task: Option<String>,
}

/// Where the records go.
pub struct Opts {
    /// `<state>/debug/runs`.
    pub runs: PathBuf,
    /// The checkpoints folder (`<state>/hub/checkpoints`) and its rule; with none, a run has no launch snapshot.
    pub checkpoints: Option<eykt::snapshot::Checkpoints>,
    /// Where each project's probes are saved (none: memory only).
    pub probes: Option<PathBuf>,
    pub store: Arc<dyn RunSink>,
    /// Whether a task is still open (its runs are kept).
    pub task_open: Arc<dyn Fn(String) -> super::BoxFut<'static, bool> + Send + Sync>,
    /// A run file's cap.
    pub file_cap: u64,
    /// The runs' key (spec §19.2): the hub's is the user's keyring ([`super::runkey::os`]); by default one in
    /// memory, made on the first run (tests).
    pub key: Arc<dyn super::runkey::KeyStore>,
}

impl Opts {
    /// The defaults for a runs folder and the checkpoints.
    pub fn new(runs: PathBuf, checkpoints: Option<eykt::snapshot::Checkpoints>) -> Opts {
        Opts {
            runs,
            checkpoints,
            probes: None,
            store: Arc::new(NoRecords),
            task_open: Arc::new(|_| Box::pin(async { false })),
            file_cap: runfile::CAP,
            key: Arc::new(super::runkey::Memory::default()),
        }
    }
}

/// A stop as the run keeps it: everything the session fetched for it, cut to CAPTURE_MAX (variables first, from the
/// last scope's end, then frames past the selected one, then threads); `cut` counts what was left out.
pub fn capture(stop: &Stop) -> Value {
    let mut scopes: Vec<(Value, Option<Vec<Value>>)> = stop
        .scopes
        .iter()
        .map(|s| (s.scope.clone(), s.variables.clone()))
        .collect();
    let mut frames = stop.frames.clone();
    let mut threads = stop.threads.clone();
    let build = |scopes: &[(Value, Option<Vec<Value>>)],
                 frames: &[Value],
                 threads: &[Value],
                 cut: u64| {
        json!({
            "epoch": stop.epoch,
            "thread": stop.thread,
            "reason": stop.reason,
            "description": stop.description,
            "threads": threads,
            "frames": frames,
            "total_frames": stop.total_frames,
            "frame": stop.frame,
            "scopes": scopes.iter().map(|(s, v)| json!({"scope": s, "variables": v})).collect::<Vec<_>>(),
            "cut": cut,
        })
    };
    let size = |v: &Value| serde_json::to_vec(v).map_or(0, |b| b.len());
    let mut cut = 0u64;
    let mut v = build(&scopes, &frames, &threads, cut);
    let mut over = size(&v).saturating_sub(CAPTURE_MAX);
    if over == 0 {
        return v;
    }
    // what each removal saves, estimated (its own JSON and a comma), then checked once at the end
    'vars: for (_, vars) in scopes.iter_mut().rev() {
        let Some(vars) = vars else { continue };
        while let Some(x) = vars.pop() {
            cut += 1;
            over = over.saturating_sub(size(&x) + 1);
            if over == 0 {
                break 'vars;
            }
        }
    }
    let keep = frames
        .iter()
        .position(|f| f.get("id").and_then(Value::as_i64) == Some(stop.frame))
        .unwrap_or(0)
        + 1;
    while over > 0 && frames.len() > keep {
        let f = frames.pop().unwrap_or_default();
        cut += 1;
        over = over.saturating_sub(size(&f) + 1);
    }
    while over > 0 && threads.len() > 1 {
        let t = threads.pop().unwrap_or_default();
        cut += 1;
        over = over.saturating_sub(size(&t) + 1);
    }
    v = build(&scopes, &frames, &threads, cut);
    // the estimate missed (escapes, the number's width): drop whole scopes' variables until it fits
    for i in (0..scopes.len()).rev() {
        if size(&v) <= CAPTURE_MAX {
            break;
        }
        if let Some(vars) = scopes[i].1.take() {
            cut += vars.len() as u64;
            v = build(&scopes, &frames, &threads, cut);
        }
    }
    v
}

/// The top frame's path and line of STOP.
fn top(stop: &Stop) -> (String, u32) {
    let f = stop.frames.first();
    (
        f.and_then(|f| f.pointer("/source/path"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        f.and_then(|f| f.get("line"))
            .and_then(Value::as_u64)
            .and_then(|l| u32::try_from(l).ok())
            .unwrap_or(0),
    )
}

/// A recording run's file, apart from the run's data ([`Live`]). The file's steps wait on the disk, so they take the
/// token, and no data lock may be held across them (`concurrency/no-guard-across-token`).
struct Writing {
    /// The order of the steps on the file (an append, a flush, a read back, the end): one at a time. A step takes its
    /// seq under the short `live` lock inside its turn and writes before the turn ends, so the frames reach the disk in
    /// seq order (a heap graph with the stop it was read at). Every step on the file takes it: `stop`, `heap_at`,
    /// `hits`, `send_hits`, `end` and `reader`.
    turn: saman::Serial,
    /// The file between steps. A step, inside the turn, takes it out under this short lock, writes with no lock held,
    /// and puts it back ([`Writing::step`]). Only a holder of the turn takes it, so it is here when no step runs; none
    /// after the run's end.
    file: Mutex<Option<RunFile>>,
}

impl Writing {
    /// F on the file, inside TURN (this run's turn); none when the run has ended.
    fn step<R>(&self, _turn: &saman::Turn<'_>, f: impl FnOnce(&mut RunFile) -> R) -> Option<R> {
        let mut file = lock(&self.file).take()?;
        let r = f(&mut file);
        *lock(&self.file) = Some(file);
        Some(r)
    }
}

/// A run being recorded.
struct Live {
    meta: RunMeta,
    /// The run's file and the order of its steps.
    writing: Arc<Writing>,
    /// When the recording started: [`Live::t_ms`] counts from here.
    t0: stund::Pace,
    seq: u64,
    rate: Rate,
    bp_hits: BTreeMap<(String, u32), u32>,
    steps: Vec<String>,
    /// (session, epoch) already recorded: a stop published again (a frame selected) is not a new stop.
    seen: BTreeSet<(String, u64)>,
    /// Each session's last stop: its epoch and its index (a heap graph read at it goes with it).
    last_stop: BTreeMap<String, (u64, u64)>,
}

impl Live {
    fn t_ms(&self) -> u64 {
        u64::try_from(self.t0.since(crate::clock::now()).as_millis()).unwrap_or(u64::MAX)
    }
}

/// The hub's recorded runs and its projects' probes.
pub struct Records {
    opts: Opts,
    sink: Arc<dyn Sink>,
    live: Mutex<BTreeMap<String, Live>>,
    /// Session → its run (children's sessions record into their root's).
    sessions: Mutex<BTreeMap<String, String>>,
    probes: Mutex<BTreeMap<String, Probes>>,
    /// Hits not yet sent to the editors, per run.
    pending: Mutex<BTreeMap<String, Vec<Value>>>,
    sending: AtomicBool,
    next: AtomicU64,
    /// Held over each read and write of a run's record that must not lose another's change (pin against end).
    pub(crate) metas: saman::Serial,
    /// When this recorder was made: a run that started before it and has no end belonged to a hub that stopped.
    born: f64,
    /// One launch snapshot at a time (they share the shadow repository's index).
    snap: Arc<saman::Serial>,
    /// The keyring's key, once read (none: the runs on disk cannot be read and nothing is recorded).
    key: Mutex<Option<runkey::Key>>,
    /// What the sessions' events record (stops, steps, hits, ends), in order and off the hub's workers: those write
    /// the run files.
    disk: crate::disk::Ordered,
    /// [test] Runs once inside a pin, between its read of the record and its write: a test sends the second writer
    /// there.
    #[cfg(test)]
    pub(crate) between: Mutex<Option<Between>>,
}

#[cfg(test)]
pub(crate) type Between = Box<dyn FnOnce(&Records, &saman::Blocking) + Send>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

/// A name safe as a file name and in a ref.
fn safe(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Records {
    pub fn new(opts: Opts, sink: Arc<dyn Sink>) -> Arc<Records> {
        let records = Arc::new(Records {
            metas: saman::Serial::new(),
            born: crate::clock::wall_secs(),
            opts,
            sink,
            live: Mutex::new(BTreeMap::new()),
            sessions: Mutex::new(BTreeMap::new()),
            probes: Mutex::new(BTreeMap::new()),
            pending: Mutex::new(BTreeMap::new()),
            sending: AtomicBool::new(false),
            next: AtomicU64::new(0),
            snap: Arc::new(saman::Serial::new()),
            key: Mutex::new(None),
            disk: crate::disk::Ordered::reporting(
                "debug:record",
                |what, e| tracing::warn!(target: "drgnx::debug", "{what}: {e}"),
            ),
            #[cfg(test)]
            between: Mutex::new(None),
        });
        records.later("close the runs of a stopped hub", |b, r| r.close_left(b));
        records
    }

    /// The runs that a stopped hub left with no end get one: the hub stopped, at the last write of their file, with
    /// its size. The record is changed as JSON, so the sealed start stays as it is and no key is needed.
    fn close_left(&self, b: &saman::Blocking) {
        let Ok(entries) = eitri::fs::read_dir(b, &self.opts.runs) else {
            return;
        };
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let Ok(text) = eitri::fs::read_to_string(b, &path) else {
                continue;
            };
            let Ok(mut record) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Ok(mut meta) = serde_json::from_value::<RunMeta>(record.clone()) else {
                continue;
            };
            if meta.ended.is_some() || meta.started >= self.born || !safe(&meta.id) {
                continue;
            }
            let file = eitri::fs::metadata(b, self.file(&meta.id, "drun")).ok();
            let written = file
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64());
            meta.ended = Some(written.unwrap_or(meta.started));
            meta.outcome = Some("the hub stopped".to_owned());
            meta.size = file.map_or(0, |m| m.len());
            record["ended"] = json!(meta.ended);
            record["outcome"] = json!(meta.outcome);
            record["size"] = json!(meta.size);
            if let Err(e) = eitri::fs::write_atomic(b, &path, &record.to_string()) {
                tracing::warn!(target: "drgnx::debug", "run {}: {e}", meta.id);
                continue;
            }
            self.put(&meta);
        }
    }

    /// F on the recorder after everything queued before it, off the hub's workers (it may write the run files): it
    /// gets the disk thread's own token.
    pub fn later(
        self: &Arc<Self>,
        what: &str,
        f: impl FnOnce(&saman::Blocking, &Arc<Records>) + Send + 'static,
    ) {
        let me = self.clone();
        self.disk.push(what.to_owned(), move |b| {
            f(b, &me);
            Ok(())
        });
    }

    /// Everything queued for the recorder so far is done: what reads the runs sees it.
    pub async fn written(&self) {
        self.disk.written().await;
    }

    fn file(&self, id: &str, ext: &str) -> PathBuf {
        self.opts.runs.join(format!("{id}.{ext}"))
    }

    /// F on ROOT's probes.
    pub fn probes<R>(
        &self,
        b: &saman::Blocking,
        root: &str,
        f: impl FnOnce(&mut Probes) -> R,
    ) -> R {
        let mut all = lock(&self.probes);
        let p = all.entry(root.to_owned()).or_insert_with(|| {
            Probes::open(
                b,
                self.opts.probes.as_ref().map(|d| {
                    d.join(format!(
                        "{:016x}.json",
                        xxhash_rust::xxh3::xxh3_64(root.as_bytes())
                    ))
                }),
            )
        });
        f(p)
    }

    /// Start recording session SESSION of ROOT: the launch snapshot, the probes, `PYTHONHASHSEED` on a Python launch
    /// (in START's arguments); the run's id.
    pub async fn begin(
        self: &Arc<Self>,
        session: &str,
        root: &str,
        start: &mut super::session::Start,
        launch: Launch,
    ) -> String {
        let ms = (crate::clock::wall_secs() * 1000.0) as u64;
        let id = format!("r{ms}-{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        // no key, no recording: nothing the program holds is written in the clear
        let key = match self.key_to_record().await {
            Ok(k) => k,
            Err(u) => {
                let why = u.why();
                tracing::info!(target: "drgnx::debug", "session {session} not recorded: {why}");
                self.sink.broadcast(
                    "debug-recording-off",
                    json!({"session": session, "root": root, "why": why, "short": u.short()}),
                    None,
                );
                return id;
            }
        };
        // the run's number, its probes and the tree's head: file and git reads, on a blocking thread
        let (me, at) = (self.clone(), root.to_owned());
        let read = crate::clock::blocking(move |b| {
            let n = me.list(b, &at).iter().map(|m| m.n).max().unwrap_or(0) + 1;
            let probes: Vec<RunProbe> = me.probes(b, &at, |p| {
                p.list()
                    .iter()
                    .filter(|p| p.enabled)
                    .map(|p| RunProbe {
                        id: p.id.clone(),
                        path: p.path.clone(),
                        line: p.line,
                        expr: p.expr.clone(),
                    })
                    .collect()
            });
            let head = crate::timeline::snapshot::head_of(b, Path::new(&at));
            (n, probes, head)
        })
        .await;
        let (n, probes, head) = match read {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(target: "drgnx::debug", "run {id} not recorded: {e}");
                return id;
            }
        };
        let snapshot = self.snapshot(root, &id).await;
        let hash_seed = if probes::lang(&start.adapter_id) == probes::Lang::Python
            && start.request == super::session::Request::Launch
        {
            Some(seed(&mut start.arguments, launch.hash_seed, &id))
        } else {
            None
        };
        let meta = RunMeta {
            id: id.clone(),
            n,
            root: root.to_owned(),
            session: session.to_owned(),
            name: start.name.clone(),
            adapter_id: start.adapter_id.clone(),
            request: match start.request {
                super::session::Request::Launch => "launch".into(),
                super::session::Request::Attach => "attach".into(),
            },
            config_hash: launch.config_hash,
            start: launch.start,
            snapshot,
            head,
            unsaved: launch.unsaved,
            hash_seed,
            started: crate::clock::wall_secs(),
            task: launch.task,
            probes,
            stops_to_probe: probes::stops_to_probe(&start.adapter_id),
            fork: launch.fork,
            ..RunMeta::default()
        };
        // the run file made and its meta written, on a blocking thread
        let (me, path, cap, m) = (
            self.clone(),
            self.file(&id, "drun"),
            self.opts.file_cap,
            meta.clone(),
        );
        let made = crate::clock::blocking(move |b| {
            let f = RunFile::create(b, &path, cap, &key)?;
            me.write_meta(b, &m);
            Ok::<_, std::io::Error>(f)
        })
        .await;
        let file = match made {
            Ok(Ok(f)) => f,
            Ok(Err(e)) => {
                tracing::warn!(target: "drgnx::debug", "run {id} not recorded: {e}");
                return id;
            }
            Err(e) => {
                tracing::warn!(target: "drgnx::debug", "run {id} not recorded: {e}");
                return id;
            }
        };
        self.put(&meta);
        let rate = Rate::new((!launch.fork).then(|| probes::cap(&start.adapter_id)));
        lock(&self.live).insert(
            id.clone(),
            Live {
                meta,
                writing: Arc::new(Writing {
                    turn: saman::Serial::new(),
                    file: Mutex::new(Some(file)),
                }),
                t0: stund::Pace::sent_at(crate::clock::now()),
                seq: 0,
                rate,
                bp_hits: BTreeMap::new(),
                steps: vec![],
                seen: BTreeSet::new(),
                last_stop: BTreeMap::new(),
            },
        );
        lock(&self.sessions).insert(session.to_owned(), id.clone());
        self.publish(&id, None);
        id
    }

    /// The launch snapshot of ROOT for run ID, kept as `refs/drgnx/debug/<id>`.
    async fn snapshot(&self, root: &str, id: &str) -> Option<RunSnapshot> {
        let checkpoints = self.opts.checkpoints.clone()?;
        let source = PathBuf::from(root);
        let (c, s, name) = (
            checkpoints.clone(),
            source.clone(),
            format!("refs/drgnx/debug/{id}"),
        );
        let held = self.snap.clone();
        let r = crate::clock::blocking(move |b| {
            let _turn = held.enter(b);
            crate::timeline::snapshot::take_kept(b, &c, &s, "debug", &name)
        })
        .await;
        match r {
            Ok(Ok(tree)) => Some(RunSnapshot {
                checkpoints: checkpoints.to_path_buf(),
                source,
                tree,
            }),
            Ok(Err(e)) => {
                tracing::warn!(target: "drgnx::debug", "launch snapshot of {root}: {e}");
                None
            }
            Err(_) => None,
        }
    }

    /// CHILD (a `startDebugging` child of PARENT) records into PARENT's run.
    pub fn attach(&self, child: &str, parent: &str) {
        let mut s = lock(&self.sessions);
        if let Some(run) = s.get(parent).cloned() {
            s.insert(child.to_owned(), run);
        }
    }

    fn run_of(&self, session: &str) -> Option<String> {
        lock(&self.sessions).get(session).cloned()
    }

    /// Run RUN's file and its turn, while it records.
    fn writing(&self, run: &str) -> Option<Arc<Writing>> {
        lock(&self.live).get(run).map(|l| l.writing.clone())
    }

    /// The session asked for OP: steps are kept for the next stops (a fork repeats them).
    pub fn op(&self, session: &str, op: &Op) {
        let step = match op {
            Op::Next { .. } => "next",
            Op::StepIn { .. } => "in",
            Op::StepOut { .. } => "out",
            Op::Instruction { step: "in", .. } => "in-i",
            Op::Instruction { step: "out", .. } => "out-i",
            Op::Instruction { .. } => "next-i",
            _ => return,
        };
        let Some(run) = self.run_of(session) else {
            return;
        };
        if let Some(l) = lock(&self.live).get_mut(&run) {
            l.steps.push(step.to_owned());
        }
    }

    /// SESSION stopped (STOP): recorded once per stop.
    pub fn stop(&self, b: &saman::Blocking, session: &str, stop: &Stop) {
        let Some(run) = self.run_of(session) else {
            return;
        };
        let Some(w) = self.writing(&run) else { return };
        // the stop's seq and its frame in one turn: the frames reach the file in seq order
        let turn = w.turn.enter(b);
        let rs = {
            let mut live = lock(&self.live);
            let Some(l) = live.get_mut(&run) else { return };
            if !l.seen.insert((session.to_owned(), stop.epoch)) {
                return;
            }
            let (path, line) = top(stop);
            let t_ms = l.t_ms();
            l.seq += 1;
            let bp = stop.reason == "breakpoint";
            let bp_hit = bp.then(|| {
                let n = l.bp_hits.entry((path.clone(), line)).or_default();
                *n += 1;
                *n
            });
            let steps = if bp {
                std::mem::take(&mut l.steps)
            } else {
                l.steps.clone()
            };
            let rs = RunStop {
                index: l.seq,
                t_ms,
                reason: stop.reason.clone(),
                thread: stop.thread,
                path,
                line,
                bp_hit,
                steps: if bp { vec![] } else { steps },
                session: session.to_owned(),
            };
            if l.meta.to_stop_ms.is_none() {
                l.meta.to_stop_ms = Some(t_ms);
            }
            l.meta.stops += 1;
            l.last_stop.insert(session.to_owned(), (stop.epoch, l.seq));
            rs
        };
        w.step(&turn, |f| {
            f.append(
                b,
                Frame::Stop {
                    stop: rs.clone(),
                    capture: capture(stop),
                },
            );
            // a stop is read back at once (the strip's newest): its block is written now
            f.flush(b);
        });
        drop(turn);
        self.publish(&run, Some(&rs));
    }

    /// A heap graph (`debug/heap`'s answer) read at SESSION's stop EPOCH: kept with that stop, so a past stop shows it.
    pub fn heap(self: &Arc<Self>, session: &str, epoch: u64, graph: Value) {
        let Some(run) = self.run_of(session) else {
            return;
        };
        let session = session.to_owned();
        self.later("heap graph", move |b, r| {
            r.heap_at(b, &run, &session, epoch, graph);
        });
    }

    /// The heap graph GRAPH read at SESSION's stop EPOCH, written to run RUN's file with that stop.
    fn heap_at(&self, b: &saman::Blocking, run: &str, session: &str, epoch: u64, graph: Value) {
        let Some(w) = self.writing(run) else { return };
        // the seq read and the frame written in one turn: no frame with a later seq is before it in the file
        let turn = w.turn.enter(b);
        let (seq, stop) = {
            let live = lock(&self.live);
            let Some(l) = live.get(run) else { return };
            let Some(&(e, stop)) = l.last_stop.get(session) else {
                return;
            };
            // read at a stop the run has moved past: it is not that stop's
            if e != epoch {
                return;
            }
            (l.seq, stop)
        };
        w.step(&turn, |f| {
            f.append(b, Frame::Heap { seq, stop, graph });
            f.flush(b);
        });
    }

    /// SESSION's `output` event BODY: its probe hits are recorded; the event as the console should see it (none when
    /// every line was a hit).
    pub fn output(self: &Arc<Self>, session: &str, body: &Value) -> Option<Value> {
        let text = body
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (hits, rest) = probes::split(text);
        if hits.is_empty() {
            return Some(body.clone());
        }
        if let Some(run) = self.run_of(session) {
            self.later("probe hits", move |b, r| r.hits(b, &run, hits));
        }
        if rest.is_empty() {
            return None;
        }
        let mut b = body.clone();
        b["output"] = json!(rest);
        Some(b)
    }

    fn hits(self: &Arc<Self>, b: &saman::Blocking, run: &str, hits: Vec<(String, String, String)>) {
        let Some(w) = self.writing(run) else { return };
        // the hits' seqs and their frames in one turn: the frames reach the file in seq order
        let turn = w.turn.enter(b);
        let admitted: Vec<RunHit> = {
            let mut live = lock(&self.live);
            let Some(l) = live.get_mut(run) else { return };
            let mut admitted = vec![];
            for (probe, thread, value) in hits {
                let t_ms = l.t_ms();
                if !l.rate.admit(Duration::from_millis(t_ms)) {
                    l.meta.thinned = l.rate.thinned;
                    continue;
                }
                l.seq += 1;
                admitted.push(RunHit {
                    probe,
                    thread,
                    value,
                    seq: l.seq,
                    t_ms,
                });
            }
            admitted
        };
        let written: Vec<(RunHit, bool)> = w
            .step(&turn, |f| {
                admitted
                    .into_iter()
                    .map(|h| {
                        let kept = f.append(b, Frame::Hit(h.clone()));
                        (h, kept)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut sent = vec![];
        if let Some(l) = lock(&self.live).get_mut(run) {
            for (h, kept) in written {
                if kept {
                    l.meta.hits += 1;
                    sent.push(json!({"probe": h.probe, "thread": h.thread, "value": h.value, "seq": h.seq, "t": h.t_ms}));
                } else {
                    l.meta.dropped += 1;
                }
            }
        }
        drop(turn);
        if sent.is_empty() {
            return;
        }
        lock(&self.pending)
            .entry(run.to_owned())
            .or_default()
            .extend(sent);
        if !self.sending.swap(true, Ordering::AcqRel) {
            let me = self.clone();
            crate::clock::spawn("debug:probe-hits", async move {
                crate::clock::sleep(HITS_EVERY).await;
                // on the recorder's thread: the file's drops are read in the run's turn
                me.later("probe hits sent", |b, r| r.send_hits(b));
            });
        }
    }

    /// The batched hits go to the editors (`debug-probe-hits`), one event per run. It takes the runs' turns: the
    /// caller holds none.
    fn send_hits(&self, b: &saman::Blocking) {
        self.sending.store(false, Ordering::Release);
        let batches = std::mem::take(&mut *lock(&self.pending));
        for (run, hits) in batches {
            // the hits the file dropped: read in the run's turn (between steps the file is in its place)
            let in_file = self.writing(&run).and_then(|w| {
                let turn = w.turn.enter(b);
                w.step(&turn, |f| f.index().dropped)
            });
            let (thinned, dropped) = lock(&self.live).get(&run).map_or((0, 0), |l| {
                (l.meta.thinned, l.meta.dropped + in_file.unwrap_or(0))
            });
            self.sink.broadcast(
                "debug-probe-hits",
                json!({"run": run, "hits": hits, "thinned": thinned, "dropped": dropped}),
                None,
            );
        }
    }

    /// SESSION ended (END): a run's own session ends the run (and the runs past their time go).
    pub fn end(self: &Arc<Self>, b: &saman::Blocking, session: &str, end: &End) {
        let Some(run) = lock(&self.sessions).remove(session) else {
            return;
        };
        let Some(w) = lock(&self.live)
            .get(&run)
            .filter(|l| l.meta.session == session)
            .map(|l| l.writing.clone())
        else {
            return;
        };
        // the batched hits first: it takes the runs' turns
        self.send_hits(b);
        // the end in the run's turn: a step or a read back that waits for it finds the file ended and written
        let turn = w.turn.enter(b);
        // from here to the record's write: a pin between would be lost
        let _metas = self.metas.enter(b);
        let Some(mut l) = lock(&self.live).remove(&run) else {
            return;
        };
        lock(&self.sessions).retain(|_, r| *r != run);
        let Some(mut file) = lock(&w.file).take() else {
            return;
        };
        file.flush(b);
        drop(turn);
        l.meta.ended = Some(crate::clock::wall_secs());
        l.meta.outcome = Some(end.reason.clone());
        l.meta.exit_code = end.exit_code;
        l.meta.dropped += file.index().dropped;
        l.meta.size = file.size();
        self.write_meta(b, &l.meta);
        self.put(&l.meta);
        self.sink
            .broadcast("debug-run", run_event(&l.meta, "ended", None), None);
    }

    fn publish(&self, run: &str, stop: Option<&RunStop>) {
        let ev = lock(&self.live)
            .get(run)
            .map(|l| run_event(&l.meta, "recording", stop));
        if let Some(ev) = ev {
            self.sink.broadcast("debug-run", ev, None);
        }
    }

    /// META to the graph, without its start (the launch's values stay sealed in the run's files).
    fn put(&self, meta: &RunMeta) {
        let mut m = meta.clone();
        m.start = Value::Null;
        self.opts.store.put(&m);
    }

    /// META to its record on disk; false: no key to seal it with.
    fn write_meta(&self, b: &saman::Blocking, meta: &RunMeta) -> bool {
        annall::done(
            eitri::fs::create_dir_all(b, &self.opts.runs),
            "std::fs::create_dir_all",
        );
        let Some(key) = lock(&self.key).clone() else {
            return false;
        };
        let mut sealed = meta.clone();
        sealed.start = seal_start(&key, &meta.start);
        let text = serde_json::to_string(&sealed).unwrap_or_default();
        if let Err(e) = eitri::fs::write_atomic(b, &self.file(&meta.id, "json"), &text) {
            tracing::warn!(target: "drgnx::debug", "run {}: {e}", meta.id);
        }
        true
    }

    fn read_meta(&self, b: &saman::Blocking, id: &str) -> Option<RunMeta> {
        if !safe(id) {
            return None;
        }
        if let Some(l) = lock(&self.live).get(id) {
            return Some(l.meta.clone());
        }
        let t = eitri::fs::read_to_string(b, self.file(id, "json")).ok()?;
        serde_json::from_str(&t).ok().map(|m| self.opened(m))
    }

    /// META read from disk, its start opened (none: the key is not there).
    fn opened(&self, mut meta: RunMeta) -> RunMeta {
        meta.start = lock(&self.key)
            .as_ref()
            .and_then(|k| open_start(k, &meta.start))
            .unwrap_or(Value::Null);
        meta
    }

    /// Read the key for the runs on disk, never making one and never asking (none yet: nothing to read).
    pub async fn unlock(&self) -> Result<(), runkey::Unavailable> {
        if lock(&self.key).is_some() {
            return Ok(());
        }
        let k = self.opts.key.key(false).await?;
        *lock(&self.key) = Some(k);
        Ok(())
    }

    /// The key to record with: the one read, else the keyring's (made there if it has none: an unlocked keyring
    /// only).
    async fn key_to_record(&self) -> Result<runkey::Key, runkey::Unavailable> {
        if let Some(k) = lock(&self.key).clone() {
            return Ok(k);
        }
        let k = self.opts.key.key(true).await?;
        *lock(&self.key) = Some(k.clone());
        Ok(k)
    }

    /// Every run's record (ROOT's only, unless empty), newest first.
    pub fn list(&self, b2: &saman::Blocking, root: &str) -> Vec<RunMeta> {
        let on_disk: Vec<RunMeta> = eitri::fs::read_dir(b2, &self.opts.runs)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| eitri::fs::read_to_string(b2, e.path()).ok())
            .filter_map(|t| serde_json::from_str::<RunMeta>(&t).ok())
            .filter(|m| root.is_empty() || m.root == root)
            .collect();
        let live = lock(&self.live);
        let mut v: Vec<RunMeta> = on_disk
            .into_iter()
            .map(|mut m| {
                // the summary: its start stays sealed
                m.start = Value::Null;
                live.get(&m.id).map_or(m, |l| l.meta.clone())
            })
            .collect();
        drop(live);
        v.sort_by(|a, b| b.started.total_cmp(&a.started).then(b.n.cmp(&a.n)));
        v
    }

    /// Run ID's file read back. A live run's file is read in its turn, its pending frames written first: no step writes
    /// during the read, so it reads a prefix of the run's frames in seq order.
    fn reader(&self, b: &saman::Blocking, id: &str) -> villa::Result<Reader> {
        if !safe(id) {
            return Err(villa::Error::not_found(format!("no run {id}")));
        }
        let w = self.writing(id);
        let _turn = w.as_ref().map(|w| {
            let turn = w.turn.enter(b);
            w.step(&turn, |f| f.flush(b));
            turn
        });
        let Some(key) = lock(&self.key).clone() else {
            return Err(villa::Error::unavailable(format!(
                "run {id} cannot be read until the keyring unlocks"
            )));
        };
        Reader::open(b, &self.file(id, "drun"), &key).map_err(|e| match e {
            runfile::Unread::Io(_) => villa::Error::not_found(format!("run {id} has no file")),
            e @ runfile::Unread::Sealed => villa::Error::refused(format!("run {id} {e}")),
        })
    }

    /// Pin or unpin run ID (a pinned run is kept past the retention).
    pub fn pin(&self, b: &saman::Blocking, id: &str, pinned: bool) -> villa::Result<()> {
        let _metas = self.metas.enter(b);
        let mut meta = self
            .read_meta(b, id)
            .ok_or_else(|| villa::Error::invalid(format!("no run {id}")))?;
        if lock(&self.key).is_none() {
            return Err(villa::Error::invalid(format!(
                "run {id} cannot be changed until the keyring unlocks"
            )));
        }
        #[cfg(test)]
        if let Some(f) = lock(&self.between).take() {
            f(self, b);
        }
        meta.pinned = pinned;
        if let Some(l) = lock(&self.live).get_mut(id) {
            l.meta.pinned = pinned;
        }
        self.write_meta(b, &meta);
        self.put(&meta);
        Ok(())
    }

    /// [test] A run that is being recorded, with no debug session behind it: its file, its record and its place in
    /// the live table.
    #[cfg(test)]
    pub(crate) fn live_for_test(&self, b: &saman::Blocking, meta: RunMeta, key: runkey::Key) {
        let file = RunFile::create(b, &self.file(&meta.id, "drun"), self.opts.file_cap, &key)
            .expect("the run's file");
        *lock(&self.key) = Some(key);
        self.write_meta(b, &meta);
        lock(&self.sessions).insert(meta.session.clone(), meta.id.clone());
        let id = meta.id.clone();
        let live = Live {
            meta,
            writing: Arc::new(Writing {
                turn: saman::Serial::new(),
                file: Mutex::new(Some(file)),
            }),
            t0: stund::Pace::sent_at(crate::clock::now()),
            seq: 0,
            rate: Rate::new(None),
            bp_hits: BTreeMap::new(),
            steps: vec![],
            seen: BTreeSet::new(),
            last_stop: BTreeMap::new(),
        };
        lock(&self.live).insert(id, live);
    }

    /// Run ID for the strip: its record, its stops FROM (0-based) up to COUNT, and the probes' lanes with the hits
    /// between the first and the last of those stops (all of them when the page reaches the run's end), at most
    /// LANE_MAX a probe (the newest).
    pub fn get(
        &self,
        b2: &saman::Blocking,
        id: &str,
        from: usize,
        count: usize,
    ) -> villa::Result<Value> {
        const LANE_MAX: usize = 2000;
        let meta = self
            .read_meta(b2, id)
            .ok_or_else(|| villa::Error::invalid(format!("no run {id}")))?;
        let r = self
            .reader(b2, id)
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        let all = &r.index.stops;
        let page: Vec<&RunStop> = all.iter().skip(from).take(count).collect();
        let lo = if from == 0 {
            0
        } else {
            page.first().map_or(u64::MAX, |s| s.index)
        };
        let hi = if from + page.len() >= all.len() {
            u64::MAX
        } else {
            page.last().map_or(0, |s| s.index)
        };
        let mut lanes: BTreeMap<String, Vec<Value>> =
            meta.probes.iter().map(|p| (p.id.clone(), vec![])).collect();
        for (i, b) in r.index.blocks.iter().enumerate() {
            if b.hits == 0 || b.last < lo || b.first > hi {
                continue;
            }
            for f in r.block(i).unwrap_or_default() {
                if let Frame::Hit(h) = f
                    && h.seq >= lo
                    && h.seq <= hi
                {
                    lanes.entry(h.probe.clone()).or_default().push(
                        json!({"seq": h.seq, "t": h.t_ms, "thread": h.thread, "value": h.value}),
                    );
                }
            }
        }
        let lanes: Vec<Value> = lanes
            .into_iter()
            .map(|(probe, mut hits)| {
                let total = hits.len();
                if total > LANE_MAX {
                    hits.drain(..total - LANE_MAX);
                }
                let p = meta.probes.iter().find(|p| p.id == probe);
                json!({"probe": probe, "expr": p.map(|p| &p.expr), "path": p.map(|p| &p.path),
                       "line": p.map(|p| p.line), "hits": hits, "shown_from": total.saturating_sub(LANE_MAX)})
            })
            .collect();
        Ok(json!({
            "run": meta,
            "stops": page,
            "total": all.len(),
            "lanes": lanes,
            "more": from + page.len() < all.len(),
        }))
    }

    /// Stop INDEX of run ID: its capture, the snapshot's tree, and FILE's text as it ran (the stop's top frame's file
    /// when none), marked when it was unsaved in the editor at the launch.
    pub fn past_stop(
        &self,
        b: &saman::Blocking,
        id: &str,
        index: u64,
        file: Option<&str>,
    ) -> villa::Result<Value> {
        let meta = self
            .read_meta(b, id)
            .ok_or_else(|| villa::Error::invalid(format!("no run {id}")))?;
        let r = self
            .reader(b, id)
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        let (stop, capture) = r
            .stop(index)
            .ok_or_else(|| villa::Error::invalid(format!("run {id} has no stop {index}")))?;
        let path = file.map_or_else(|| stop.path.clone(), str::to_owned);
        let source = meta.snapshot.as_ref().and_then(|s| {
            let rel = Path::new(&path).strip_prefix(&s.source).ok()?;
            let bytes = crate::timeline::snapshot::blob(
                b,
                &s.checkpoints,
                &s.source,
                &s.tree,
                &rel.to_string_lossy(),
            )
            .ok()?;
            (bytes.len() <= SOURCE_MAX).then(|| String::from_utf8_lossy(&bytes).into_owned())
        });
        Ok(json!({
            "run": id,
            "stop": stop,
            "capture": capture,
            "heaps": r.heaps(index),
            "snapshot": meta.snapshot.as_ref().map(|s| &s.tree),
            "source": {"path": path, "text": source, "not_what_ran": meta.unsaved.contains(&path)},
        }))
    }
}

impl Records {
    /// Run ID's record from disk, with its start opened (none: no such run, or no key to open it).
    pub fn run_meta(&self, b: &saman::Blocking, id: &str) -> Option<RunMeta> {
        self.read_meta(b, id).map(|m| self.opened(m))
    }

    /// Whether run ID is being recorded now.
    pub fn is_recording(&self, id: &str) -> bool {
        lock(&self.live).contains_key(id)
    }

    /// The ids of the runs the disk engine never plans (they are its active pins): a run being recorded, one whose end
    /// was not recorded, a pinned one and one whose task is still open.
    pub async fn kept_ids(self: &Arc<Self>) -> BTreeSet<String> {
        let me = self.clone();
        let Ok(all) = crate::clock::blocking(move |b| me.list(b, "")).await else {
            return BTreeSet::new();
        };
        let live: BTreeSet<String> = lock(&self.live).keys().cloned().collect();
        let mut open_tasks = BTreeSet::new();
        for t in all
            .iter()
            .filter_map(|m| m.task.clone())
            .collect::<BTreeSet<_>>()
        {
            if (self.opts.task_open)(t.clone()).await {
                open_tasks.insert(t);
            }
        }
        all.iter()
            .filter(|m| {
                live.contains(&m.id)
                    || m.ended.is_none()
                    || m.pinned
                    || m.task.as_ref().is_some_and(|t| open_tasks.contains(t))
            })
            .map(|m| m.id.clone())
            .collect()
    }

    /// Run ID removed: its three files and its snapshot ref, the record told it is gone. The bytes the files held. The
    /// disk engine decides which run goes ([`RunMeta`] says what keeps one); this is only the removal, which needs git
    /// for the ref.
    pub fn remove_run(&self, b: &saman::Blocking, id: &str) -> villa::Result<u64> {
        if !safe(id) {
            return Err(villa::Error::refused(format!("{id:?} is not a run's name")));
        }
        let snapshot = self.read_meta(b, id).and_then(|m| m.snapshot);
        let mut freed = 0;
        for ext in ["drun", "drun.idx", "json"] {
            let file = self.file(id, ext);
            match eitri::fs::metadata(b, &file) {
                Ok(m) => {
                    freed += m.len();
                    eitri::fs::remove_file(b, &file)?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        if let Some(s) = snapshot {
            annall::done(
                crate::timeline::snapshot::drop_kept(
                    b,
                    &s.checkpoints,
                    &s.source,
                    &format!("refs/drgnx/debug/{id}"),
                ),
                "crate::timeline::snapshot::drop_kept",
            );
        }
        self.opts.store.gone(id);
        Ok(freed)
    }
}

impl Runs for Records {
    fn capture(&self, b: &saman::Blocking, id: &str, index: u64) -> Option<Value> {
        self.reader(b, id).ok()?.stop(index).map(|(_, c)| c)
    }

    fn run(&self, b: &saman::Blocking, id: &str) -> Option<RunInfo> {
        let r = self.reader(b, id).ok()?;
        let meta = self.read_meta(b, id)?;
        let hits = r
            .frames()
            .into_iter()
            .filter_map(|f| match f {
                Frame::Hit(h) => Some(h),
                _ => None,
            })
            .collect();
        Some(RunInfo {
            id: meta.id,
            root: meta.root,
            start: meta.start,
            config_hash: meta.config_hash,
            adapter_id: meta.adapter_id,
            request: meta.request,
            snapshot: meta.snapshot,
            hash_seed: meta.hash_seed,
            to_stop_ms: meta.to_stop_ms,
            stops: r.index.stops.clone(),
            probes: meta.probes,
            hits,
            imported: meta.imported.is_some(),
        })
    }
}

const START_AAD: &[u8] = b"drun start";

/// A run's START sealed for its record on disk: `{"sealed": <hex of the salt, the nonce and the sealed JSON>}`.
fn seal_start(key: &runkey::Key, start: &Value) -> Value {
    let salt = runkey::new_salt();
    let sealed =
        FileKey::new(key, &salt).seal(START_AAD, &serde_json::to_vec(start).unwrap_or_default());
    let mut bytes = salt.to_vec();
    bytes.extend_from_slice(&sealed);
    json!({ "sealed": hex(&bytes) })
}

/// The start [`seal_start`] sealed, opened with KEY.
fn open_start(key: &runkey::Key, sealed: &Value) -> Option<Value> {
    let bytes = unhex(sealed.get("sealed")?.as_str()?)?;
    let (salt, rest) = bytes.split_at_checked(SALT_LEN)?;
    let plain = FileKey::new(key, salt.try_into().ok()?).open(START_AAD, rest)?;
    serde_json::from_slice(&plain).ok()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// `debug-run`'s data for META in STATE, with the stop just recorded.
fn run_event(meta: &RunMeta, state: &str, stop: Option<&RunStop>) -> Value {
    json!({
        "run": meta.id,
        "n": meta.n,
        "root": meta.root,
        "session": meta.session,
        "name": meta.name,
        "state": state,
        "stops": meta.stops,
        "hits": meta.hits,
        "thinned": meta.thinned,
        "dropped": meta.dropped,
        "stops_to_probe": meta.stops_to_probe,
        "outcome": meta.outcome,
        "stop": stop,
    })
}

/// The `PYTHONHASHSEED` of a Python launch whose arguments are ARGS: the configuration's own, else WANT, else one
/// picked from the run's ID; set in ARGS' `env`.
fn seed(args: &mut Value, want: Option<u32>, id: &str) -> u32 {
    let own = args
        .pointer("/env/PYTHONHASHSEED")
        .and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .and_then(|s| s.parse::<u32>().ok());
    if let Some(s) = own {
        return s;
    }
    // 0 turns hashing's randomisation off, which no ordinary run has: a seed from 1
    let s = want.unwrap_or_else(|| {
        u32::try_from(xxhash_rust::xxh3::xxh3_64(id.as_bytes()) % u64::from(u32::MAX - 1))
            .unwrap_or(1)
            + 1
    });
    if let Value::Object(m) = args {
        let env = m.entry("env").or_insert_with(|| json!({}));
        if let Value::Object(e) = env {
            e.insert("PYTHONHASHSEED".into(), json!(s.to_string()));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    //! The run file's order with writers and readers on other threads: the run's turn ([`Writing`]).
    use super::*;

    const HITS: u64 = 400;
    const HEAPS: usize = 200;

    /// Records with run `r1` recording into a file under D, its session `s1` stopped at epoch 1 (stop 0).
    fn recording(b: &saman::Blocking, d: &Path) -> Arc<Records> {
        let opts = Opts::new(
            d.join("runs"),
            Some(eykt::snapshot::Checkpoints::unguarded(d.join("cp"))),
        );
        // made on a runtime: the recorder queues its first pass over the runs at its start
        let rt = saman::Executor::new(1).unwrap();
        let sink = Arc::new(crate::tests_record::Events::default());
        let rec = rt.drive(async { Records::new(opts, sink) });
        let key = runkey::random_key();
        *lock(&rec.key) = Some(key.clone());
        let file = RunFile::create(b, &rec.file("r1", "drun"), runfile::CAP, &key).unwrap();
        lock(&rec.live).insert(
            "r1".into(),
            Live {
                meta: RunMeta {
                    id: "r1".into(),
                    session: "s1".into(),
                    ..RunMeta::default()
                },
                writing: Arc::new(Writing {
                    turn: saman::Serial::new(),
                    file: Mutex::new(Some(file)),
                }),
                t0: stund::Pace::sent_at(crate::clock::now()),
                seq: 0,
                rate: Rate::new(None),
                bp_hits: BTreeMap::new(),
                steps: vec![],
                seen: BTreeSet::new(),
                last_stop: BTreeMap::from([("s1".to_owned(), (1, 0))]),
            },
        );
        lock(&rec.sessions).insert("s1".into(), "r1".into());
        // the hits' batch to the editors is not under test (it runs on a runtime): marked as already on its way
        rec.sending.store(true, Ordering::Release);
        rec
    }

    fn hit(i: u64) -> Vec<(String, String, String)> {
        vec![("p1".into(), "1".into(), format!("{i}"))]
    }

    /// The run file's frames, read back through the recorder.
    fn frames(b: &saman::Blocking, rec: &Records) -> Vec<Frame> {
        rec.reader(b, "r1").unwrap().frames()
    }

    /// The order every read must show: seqs never go back, and the hits are 1..=HITS, each once.
    fn assert_in_order(frames: &[Frame]) {
        assert!(
            frames.windows(2).all(|w| w[0].seq() <= w[1].seq()),
            "the frames are in seq order: {:?}",
            frames.iter().map(Frame::seq).collect::<Vec<_>>()
        );
        let hits: Vec<u64> = frames
            .iter()
            .filter_map(|f| match f {
                Frame::Hit(h) => Some(h.seq),
                _ => None,
            })
            .collect();
        assert_eq!(
            hits,
            (1..=HITS).collect::<Vec<_>>(),
            "every hit, once, in seq order"
        );
    }

    /// Probe hits and heap graphs written to one run from two threads at once: the file's frames are in seq order and
    /// none is lost. Catches a seq taken in another turn than its frame's write (a heap graph read at seq N reaches the
    /// file after hit N+1), a step that writes without the run's turn (the file taken out by two steps: a frame lost),
    /// and a read back that does not write the pending frames first (the last hits missing).
    #[test]
    fn two_writers_on_one_run_keep_the_seq_order() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let rec = recording(b, d.path());
            let h = rec.clone();
            let hits = saman::spawn_thread("record-hits", move |b| {
                for i in 0..HITS {
                    h.hits(b, "r1", hit(i));
                }
            })
            .unwrap();
            let g = rec.clone();
            let heaps = saman::spawn_thread("record-heaps", move |b| {
                for i in 0..HEAPS {
                    g.heap_at(b, "r1", "s1", 1, json!({"graph": "g", "n": i}));
                }
            })
            .unwrap();
            saman::join(b, hits).unwrap();
            saman::join(b, heaps).unwrap();
            let all = frames(b, &rec);
            assert_in_order(&all);
            assert_eq!(
                all.iter()
                    .filter(|f| matches!(f, Frame::Heap { .. }))
                    .count(),
                HEAPS,
                "every heap graph"
            );
        })
        .unwrap();
    }

    /// Reads back while a writer appends: each read is a prefix of the run's last frames. Catches a read back that
    /// flushes without the run's turn (it takes the file out from under the writer: hits lost) and a read that a
    /// write runs into (a frame in it that the last read does not have at that place).
    #[test]
    fn a_read_during_appends_reads_a_prefix() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let rec = recording(b, d.path());
            let h = rec.clone();
            let writer = saman::spawn_thread("record-writer", move |b| {
                for i in 0..HITS {
                    h.hits(b, "r1", hit(i));
                    if i % 10 == 0 {
                        h.heap_at(b, "r1", "s1", 1, json!({"graph": "g", "n": i}));
                    }
                }
            })
            .unwrap();
            let reads: Vec<Vec<Frame>> = (0..50).map(|_| frames(b, &rec)).collect();
            saman::join(b, writer).unwrap();
            let all = frames(b, &rec);
            assert_in_order(&all);
            for (n, r) in reads.iter().enumerate() {
                assert!(r.len() <= all.len(), "read {n} is longer than the run");
                assert_eq!(r[..], all[..r.len()], "read {n} is a prefix of the run");
            }
        })
        .unwrap();
    }
}
