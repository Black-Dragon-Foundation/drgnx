//! Other agent CLIs' past sessions (Claude Code, Codex): found in the CLIs' own folders, read read-only
//! through `minni`, indexed in `<state>/hub/history.db` (mode 0600, apart from work.db) with the transcripts' text in
//! an FTS5 table after the transcript redaction, and searched and opened by the hub's `agents/history/*` methods
//! (`ratatoskr::agents::past`; hub-built rows are switched off; the client draws the list).  Resume here
//! (`agents/history/resume`) starts a drgnx session on a copy of that one file, in the session's own folder
//! (`dromi::keep_past`); the CLI's own file is never written.
//!
//! Privacy: the hub only ever reads those folders (opened read-only, never following a link); the user's words stay
//! here (no model, no other index); the methods are the user's alone, and no agent tool reaches them.

use minni::Reader;
/// The programs whose conversations are read, as the crates above see them.
pub use minni::{Now, PROGRAMS, Provider, Running, service_name};
use runstav::methods::past::{PastDrift, PastHit, PastSession, Program};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use urdr::Connection;

/// The index's file name in `<state>/hub`.
pub const DB: &str = "history.db";
/// A session file larger than this is not read.
const MAX_FILE: u64 = 512 << 20;
/// The readers kept for reading on from an offset (the files changed last).
const READERS: usize = 32;
/// The sessions of the list, at most.
const LIST: usize = 2000;
/// The view prefix of a past session's transcript.
pub const VIEW: &str = "agent-history/";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

pub fn program_of(p: Provider) -> Program {
    let p = p.program();
    Program {
        word: p.word().to_owned(),
        name: p.name().to_owned(),
        sign: p.sign().to_owned(),
    }
}

/// The program that the word of a request names.
pub fn provider_by(word: &str) -> villa::Result<Provider> {
    Provider::from_name(word)
        .ok_or_else(|| villa::Error::invalid(format!("no program {word} has conversations here")))
}

/// The CLIs' folders, by the rules the editor's config uses: Claude `$CLAUDE_CONFIG_DIR`, else `~/.claude`; Codex
/// `$CODEX_HOME`, else `~/.codex`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Roots {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    /// Files whose change time is older than this many days are not read (0: no cap).
    pub days: u32,
}

/// A session file found: its CLI, path, size and change time (ns).
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub provider: Provider,
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
}

impl Roots {
    pub fn of(home: &Path, var: impl Fn(&str) -> Option<String>) -> Roots {
        let root = |p: Provider| Some(p.program().root(home, &var));
        Roots {
            claude: root(Provider::Claude),
            codex: root(Provider::Codex),
            days: 0,
        }
    }

    /// Only the CLIs NAMES lists ("claude", "codex"; `agents.history-providers`).
    pub fn only(mut self, names: &[String]) -> Roots {
        let on = |n: &str| names.iter().any(|x| x == n);
        if !on("claude") {
            self.claude = None;
        }
        if !on("codex") {
            self.codex = None;
        }
        self
    }

    /// Only files changed within the last DAYS days (`agents.history-days`; 0 reads all).
    pub fn within(mut self, days: u32) -> Roots {
        self.days = days;
        self
    }

    /// The root PROVIDER's files live under.
    pub fn root(&self, p: Provider) -> Option<&Path> {
        match p {
            Provider::Claude => self.claude.as_deref(),
            Provider::Codex => self.codex.as_deref(),
        }
    }

    /// Every session file under the roots (never through a link): Claude's `projects/*/*.jsonl`, Codex's
    /// `sessions/YYYY/MM/DD/rollout-*.jsonl` and `archived_sessions/*.jsonl`.
    pub fn files(&self, b: &saman::Blocking) -> Vec<Found> {
        let mut out = self.walk(b, &mut Walk::default()).fresh;
        out.sort_by_key(|f| std::cmp::Reverse(f.mtime));
        out
    }

    /// The walk W remembers: a leaf folder W has read is taken as it was unless the OS named it (`Walk::touch`), and
    /// every folder is read by a walk that follows `Walk::default()` (the start, or events lost).  The folders'
    /// listing is always read, so a new folder is found.  Only the folders read are in `fresh`.
    pub fn walk(&self, b: &saman::Blocking, w: &mut Walk) -> Walked {
        let now = crate::clock::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as i64);
        let ctx = Ctx {
            read_all: !w.settled,
            cutoff: (self.days > 0).then(|| now - i64::from(self.days) * 86_400 * 1_000_000_000),
        };
        let mut out = Walked::default();
        let mut leaf = |dir: &Path, p: Provider, want: &dyn Fn(&str) -> bool| {
            leaf_in(b, dir, p, want, w, &ctx, &mut out)
        };
        if let Some(r) = &self.claude {
            for d in dirs_in(b, &r.join("projects")) {
                leaf(&d, Provider::Claude, &|n| n.ends_with(".jsonl"));
            }
        }
        if let Some(r) = &self.codex {
            let rollout = |n: &str| n.starts_with("rollout-") && n.ends_with(".jsonl");
            for y in dirs_in(b, &r.join("sessions")) {
                for m in dirs_in(b, &y) {
                    for d in dirs_in(b, &m) {
                        leaf(&d, Provider::Codex, &rollout);
                    }
                }
            }
            leaf(&r.join("archived_sessions"), Provider::Codex, &rollout);
        }
        w.settled = true;
        w.touched.clear();
        out
    }
}

/// What `Roots::walk` remembers between walks: the leaf folders it has read, and the ones the OS named since. A
/// default walk has read nothing, so its first walk reads every folder.
#[derive(Default)]
pub struct Walk {
    dirs: HashSet<PathBuf>,
    touched: HashSet<PathBuf>,
    settled: bool,
}

impl Walk {
    /// The OS named PATH (a session file, or a folder): its folder is read at the next walk.
    pub fn touch(&mut self, path: &Path) {
        self.touched.insert(path.to_path_buf());
        if let Some(parent) = path.parent() {
            self.touched.insert(parent.to_path_buf());
        }
    }
}

/// The files of the folders read this walk, and the folders (with their file counts) taken as they were.
#[derive(Default)]
pub struct Walked {
    pub fresh: Vec<Found>,
    /// The folders read this walk (even when empty), and the ones taken as they were.
    pub read: HashSet<PathBuf>,
    pub cached: HashSet<PathBuf>,
}

struct Ctx {
    read_all: bool,
    cutoff: Option<i64>,
}

fn leaf_in(
    b: &saman::Blocking,
    dir: &Path,
    p: Provider,
    want: &dyn Fn(&str) -> bool,
    w: &mut Walk,
    ctx: &Ctx,
    out: &mut Walked,
) {
    if eitri::fs::metadata(b, dir).is_err() {
        w.dirs.remove(dir);
        return;
    }
    if !ctx.read_all && w.dirs.contains(dir) && !w.touched.contains(dir) {
        out.cached.insert(dir.to_path_buf());
        return;
    }
    out.read.insert(dir.to_path_buf());
    let before = out.fresh.len();
    files_in(b, dir, p, want, &mut out.fresh);
    if let Some(c) = ctx.cutoff {
        let mut i = before;
        while i < out.fresh.len() {
            if out.fresh[i].mtime < c {
                out.fresh.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }
    w.dirs.insert(dir.to_path_buf());
}

fn parent_of(path: &str) -> PathBuf {
    Path::new(path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// The folders in DIR (not links).
fn dirs_in(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

fn files_in(
    b: &saman::Blocking,
    dir: &Path,
    p: Provider,
    want: impl Fn(&str) -> bool,
    out: &mut Vec<Found>,
) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(t) = e.file_type() else { continue };
        if !t.is_file() || !e.file_name().to_str().is_some_and(&want) {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        out.push(Found {
            provider: p,
            path: e.path(),
            size: m.len(),
            mtime: mtime_of(&m),
        });
    }
}

fn mtime_of(m: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    m.mtime() * 1_000_000_000 + m.mtime_nsec()
}

/// PATH opened read-only, never through a link.
fn open_ro(b: &saman::Blocking, path: &Path) -> std::io::Result<std::fs::File> {
    eitri::open_read(b, path).map_err(std::io::Error::from)
}

const SCHEMA: &str = "
create table if not exists session (
  key text primary key, provider text not null, sid text not null, path text not null unique, cwd text,
  title text not null, branch text, started text, updated text, turns integer not null, size integer not null,
  mtime integer not null, off integer not null, entries integer not null, lines integer not null,
  unknown integer not null, by_program integer not null);
create virtual table if not exists turn using fts5(key unindexed, idx unindexed, text);
";

fn create() -> String {
    SCHEMA.to_string()
}

/// The past sessions' index: derived (read again from the transcripts, no backup). Number 3: a file of a lower number is
/// below the base and is made again (2 had no `by_program`, 1 no format-drift columns).
pub(crate) static SCHEMA_CHAIN: urdr::Schema = urdr::Schema {
    file: "hub/history.db",
    place: urdr::schema::Place::One(urdr::schema::Root::State, "hub/history.db"),
    class: urdr::schema::Class::Derived,
    base: 3,
    create,
    steps: &[],
    refill: urdr::schema::Refill::OwnerPass,
    commit: None,
};

inventory::submit!(urdr::schema::Registered(&SCHEMA_CHAIN));

/// The index at DB_PATH and its side files, deleted by the schema manager (the file is derived: it is read again from
/// the transcripts when it is on). The one place that deletes them.
fn remove_index(b: &saman::Blocking, db_path: &Path) {
    annall::done(
        urdr::schema::remove_derived(b, &SCHEMA_CHAIN, db_path),
        "urdr::schema::remove_derived",
    );
}

/// The index's store: the thread that owns the file's one writer connection, and the handle that asks it, on the
/// background lane (the index is derived and nobody waits for it: a scan's writes give way to every interactive request
/// of a store on the same disk). A request runs on the store thread; a scan, which runs on a blocking thread, waits for
/// its answer through `saman::apart`.
struct Db {
    store: urdr::Store,
    handle: urdr::Handle,
}

impl Db {
    /// Returns once the index's disk is not saturated ([`urdr::pressure::calm`]): a scan waits here before it reads and
    /// writes, so the history of the CLIs never adds to a disk that cannot keep up. The wait ends on the disk's next
    /// reading. Blocking: a scan, which runs on the blocking pool, is its one caller.
    fn calm(&self, b: &saman::Blocking) {
        let mut watch = self.handle.pressure_watch();
        if let Err(e) = saman::apart(b, "fylgja-calm", async move {
            urdr::pressure::calm(&mut watch).await;
        }) {
            tracing::warn!("past sessions: the wait for a calm disk did not run: {e}");
        }
    }

    /// The store thread stopped, and its connection closed: the index may be opened again, or deleted. (Blocking: a
    /// scan, which runs on the blocking pool, is its one caller.)
    fn end(self) {
        let Db { store, handle } = self;
        drop(handle);
        store.shutdown();
    }

    /// F on the store thread, outside a transaction.
    fn read<R: Send + 'static>(
        &self,
        b: &saman::Blocking,
        f: impl FnOnce(&Connection) -> urdr::Result<R> + Send + 'static,
    ) -> villa::Result<R> {
        saman::apart(b, "fylgja-history", self.handle.read(f))?
            .map_err(|e| villa::Error::invalid(e.to_string()))
    }

    /// F on the store thread in one transaction: committed on `Ok`, rolled back on `Err`.
    fn write<R: Send + 'static>(
        &self,
        b: &saman::Blocking,
        f: impl FnOnce(&Connection) -> urdr::Result<R> + Send + 'static,
    ) -> villa::Result<R> {
        saman::apart(b, "fylgja-history", self.handle.write(f))?
            .map_err(|e| villa::Error::invalid(e.to_string()))
    }
}

/// The index at PATH, made with mode 0600 when missing (and set back to it when it is not), and its store thread.
fn open_db(b: &saman::Blocking, path: &Path, disks: &urdr::disk::Disks) -> villa::Result<Db> {
    if let Some(dir) = path.parent() {
        eitri::fs::create_dir_all(b, dir)
            .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
    }
    let f = eitri::open_append(b, path, Some(0o600))
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    let (store, handle) = urdr::Store::spawn_on(
        b,
        urdr::StoreSpec {
            path: path.to_path_buf(),
            mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
            must_exist: false,
            schema: Some(&SCHEMA_CHAIN),
        },
        disks,
        saman::beat::Health::Shown,
    )
    .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    Ok(Db {
        store,
        handle: handle.background(),
    })
}

/// One indexed session's row.
#[derive(Clone, Debug, PartialEq)]
struct Indexed {
    key: String,
    path: String,
    size: u64,
    mtime: i64,
    off: u64,
    entries: u64,
}

/// A file read for one batch of a scan: what the store thread needs to index it.
struct Item {
    found: Found,
    rd: Reader,
    /// The file's row in the index before this scan.
    row: Option<Indexed>,
    old_entries: u64,
}

/// How many files one transaction of the store thread indexes: a first scan of a large history is many short
/// transactions, so that a request of another store, or a search of this index, is never held for the whole backfill.
const BATCH: usize = 64;

/// What a transcript turn adds to the index: an entry's words (a tool call's title only), redacted.
fn index_text(e: &Value) -> Option<String> {
    let t = match e["type"].as_str()? {
        "user" | "agent" | "thought" | "notice" | "error" => e["text"].as_str()?,
        "tool" => e["title"].as_str()?,
        _ => return None,
    };
    let t = t.trim();
    (!t.is_empty()).then(|| crate::transcript::redact(t))
}

/// A file counts as drifted from the format at this share of unknown lines, over at least this many lines.
const DRIFT_PCT: i64 = 20;
const DRIFT_LINES: i64 = 10;

/// The past sessions: where the index is, what it reads and the readers kept.
///
/// Two short locks and a turn. `cfg` is short: a handler on a runtime worker takes it for a copy, never across IO.
/// `scan_turn` makes a whole scan one step at a time: only the scans, which run on the blocking pool, enter it; no
/// handler waits for it. `state` is the scan's own data behind a short lock: a scan takes it out for the scan and puts it
/// back after, under the turn. A read of the index (`search`, `find`, `drift`) opens its own read-only connection, so it
/// never waits for a scan either.
#[derive(Default)]
pub struct History {
    cfg: Mutex<Cfg>,
    scan_turn: saman::Serial,
    state: Mutex<ScanState>,
    /// The list as last read from the index, newest first.
    list: Mutex<Vec<PastSession>>,
    /// Files opened to read since the start.
    reads: std::sync::atomic::AtomicU64,
    /// A folder that keeps sessions could not be watched.
    unwatched: std::sync::atomic::AtomicBool,
}

/// What the scan reads and where it writes, as `configure` and `off` last said.
#[derive(Default)]
struct Cfg {
    db_path: Option<PathBuf>,
    roots: Option<Roots>,
    /// Bumped when the index is another file, or gone (`off`): the scan's state is made again.
    db_epoch: u64,
    /// Bumped when the roots (or the index) change: every folder is read again.
    walk_epoch: u64,
    /// The disks of the hub that the index's store joins (none: a private one, alone on its disk).
    disks: Option<urdr::disk::Disks>,
}

#[derive(Default)]
struct ScanState {
    db: Option<Db>,
    /// The disks the index's store joins when it is opened (`Cfg::disks`, as the scan took it).
    disks: Option<urdr::disk::Disks>,
    /// The epochs of `Cfg` this state was made at.
    db_epoch: u64,
    walk_epoch: u64,
    readers: Vec<(PathBuf, Reader)>,
    /// The indexed files by path, as the index has them (loaded once, kept current by each scan).
    known: Option<HashMap<String, Indexed>>,
    /// How many indexed files each leaf folder holds (the known ones, by their parent).
    per_dir: HashMap<PathBuf, usize>,
    walk: Walk,
    /// The list has been read from the index since it was opened.
    listed: bool,
}

impl History {
    /// How many past sessions the list holds, as last read from the index.
    pub fn count(&self) -> usize {
        lock(&self.list).len()
    }

    /// The hub's stop: the index's store thread (if a scan opened it) is asked to end, and joined; the file is free when
    /// this returns. Blocking. The scans are one step each ([`History::scan`]), so a scan that runs now ends first.
    pub fn close(&self, b: &saman::Blocking) {
        let _turn = self.scan_turn.enter(b);
        let db = lock(&self.state).db.take();
        if let Some(db) = db {
            db.end();
        }
    }

    /// Read the CLIs' folders ROOTS into the index at DB_PATH from now on.
    pub fn configure(&self, db_path: PathBuf, roots: Roots) {
        self.configure_on(db_path, roots, None);
    }

    /// [`History::configure`] with the index's store on DISKS (the hub's: its disk's one pressure is the state a scan waits
    /// on).
    pub fn configure_on(&self, db_path: PathBuf, roots: Roots, disks: Option<urdr::disk::Disks>) {
        let mut c = lock(&self.cfg);
        c.disks = disks;
        if c.db_path.as_ref() != Some(&db_path) {
            c.db_epoch += 1;
            c.walk_epoch += 1;
        }
        c.db_path = Some(db_path);
        if c.roots.as_ref() != Some(&roots) {
            // other roots (or another cap): every folder is read again
            c.walk_epoch += 1;
        }
        c.roots = Some(roots);
    }

    /// Past sessions turned off (`agents.history`): nothing is read any more, and the index at DB_PATH is
    /// deleted with what it holds. A scan that runs meanwhile ends with nothing kept (it sees the epoch moved).
    pub fn off(&self, b: &saman::Blocking, db_path: &Path) {
        {
            let mut c = lock(&self.cfg);
            c.db_epoch += 1;
            c.walk_epoch += 1;
            c.roots = None;
        }
        remove_index(b, db_path);
        lock(&self.list).clear();
    }

    pub fn roots(&self) -> Option<Roots> {
        lock(&self.cfg).roots.clone()
    }

    /// The folders scanned (the indexer's deny list takes them too).
    pub fn dirs(&self) -> Vec<PathBuf> {
        let Some(r) = self.roots() else {
            return Vec::new();
        };
        [r.claude, r.codex].into_iter().flatten().collect()
    }

    /// Scan the roots now (blocking): new and changed files read (an append from its offset), gone ones dropped.  The
    /// answer is how many sessions are indexed.
    pub fn scan(&self, b: &saman::Blocking) -> villa::Result<u64> {
        self.scan_changed(b).map(|(n, _)| n)
    }

    /// Files opened to read since the start (a scan that finds nothing new opens none).
    /// The past sessions as last read from the index, newest first.
    pub fn sessions(&self) -> Vec<PastSession> {
        lock(&self.list).clone()
    }

    /// A change of another program's sessions is not seen by itself: a folder could not be watched.
    pub fn unwatched(&self) -> bool {
        self.unwatched.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_unwatched(&self, unwatched: bool) {
        self.unwatched
            .store(unwatched, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn reads(&self) -> u64 {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test: what a scan holds while it runs (its turn); a handler's call must answer while this is held.
    #[cfg(test)]
    fn hold_scan(&self, b: &saman::Blocking) -> saman::Turn<'_> {
        self.scan_turn.enter(b)
    }

    /// `scan`, and whether the index changed: every folder is read again (the start, or the OS lost events).  The walk
    /// is stat-only: the files' size and change time are compared with the known ones held in memory; when nothing is
    /// new, changed or gone nothing is opened, written or listed.
    pub fn scan_changed(&self, b: &saman::Blocking) -> villa::Result<(u64, bool)> {
        self.scan_with(b, None)
    }

    /// The same, for what the OS named: only the folders of PATHS are read again, the others are taken as they were.
    /// The first scan after the index is opened (or `configure`d) reads every folder.
    pub fn scan_touched(
        &self,
        b: &saman::Blocking,
        paths: &[PathBuf],
    ) -> villa::Result<(u64, bool)> {
        self.scan_with(b, Some(paths))
    }

    /// One scan: it takes what `configure` said (a short lock), then the scan's own state for as long as it runs. A
    /// `configure` or `off` meanwhile moves an epoch, and the list of this scan is then not kept.
    fn scan_with(
        &self,
        b: &saman::Blocking,
        touched: Option<&[PathBuf]>,
    ) -> villa::Result<(u64, bool)> {
        let (roots, db_path, db_epoch, walk_epoch, disks) = {
            let c = lock(&self.cfg);
            let (Some(roots), Some(path)) = (c.roots.clone(), c.db_path.clone()) else {
                return Ok((0, false));
            };
            (roots, path, c.db_epoch, c.walk_epoch, c.disks.clone())
        };
        // The turn makes the whole scan atomic against the other scans (the only takers of the state). The state is taken
        // out of its lock for the scan and put back after, so no guard lives across the token steps. Nobody else reads
        // it: the readers use the list and the index, which change only when a scan ends (the list in one swap, the
        // index in one transaction), so a reader sees the answer of the scan before or after this one, never the
        // default state that stands in the lock meanwhile.
        let _turn = self.scan_turn.enter(b);
        let mut st = std::mem::take(&mut *lock(&self.state));
        st.disks = disks;
        let r = self.scan_locked(
            b,
            &mut st,
            &db_path,
            &roots,
            (db_epoch, walk_epoch),
            touched,
        );
        *lock(&self.state) = st;
        let (n, changed, list) = r?;
        if let Some(list) = list {
            let turned_off = {
                let c = lock(&self.cfg);
                if c.db_epoch == db_epoch {
                    *lock(&self.list) = list;
                    false
                } else {
                    c.roots.is_none()
                }
            };
            if turned_off {
                // turned off while this scan ran: the file it made is not kept
                remove_index(b, &db_path);
            }
        }
        Ok((n, changed))
    }

    /// The scan over STATE, made again first when an epoch moved (the caller holds the turn and took STATE out of its lock).
    fn scan_locked(
        &self,
        b: &saman::Blocking,
        st: &mut ScanState,
        db_path: &Path,
        roots: &Roots,
        (db_epoch, walk_epoch): (u64, u64),
        touched: Option<&[PathBuf]>,
    ) -> villa::Result<(u64, bool, Option<Vec<PastSession>>)> {
        if st.db_epoch != db_epoch {
            if let Some(db) = st.db.take() {
                db.end();
            }
            st.known = None;
            st.listed = false;
            st.readers.clear();
            st.walk = Walk::default();
            st.db_epoch = db_epoch;
            st.walk_epoch = walk_epoch;
        } else if st.walk_epoch != walk_epoch {
            // other roots (or another cap): every folder is read again
            st.walk = Walk::default();
            st.walk_epoch = walk_epoch;
        }
        self.scan_in(b, st, db_path, roots, touched)
    }

    /// The scan over STATE (the scan's own, held by the caller): the new list when the index changed.
    fn scan_in(
        &self,
        b: &saman::Blocking,
        i: &mut ScanState,
        db_path: &Path,
        roots: &Roots,
        touched: Option<&[PathBuf]>,
    ) -> villa::Result<(u64, bool, Option<Vec<PastSession>>)> {
        if i.db.is_none() {
            let disks = i.disks.clone().unwrap_or_default();
            i.db = Some(open_db(b, db_path, &disks)?);
            i.known = None;
            i.walk = Walk::default();
            i.listed = false;
        }
        // the one wait of this producer: a saturated disk holds the scan (it reads and writes after the disk is calm)
        if let Some(db) = &i.db {
            db.calm(b);
        }
        match touched {
            Some(paths) if i.listed => {
                for p in paths {
                    i.walk.touch(p);
                }
            }
            _ => i.walk = Walk::default(),
        }
        let ScanState {
            db,
            readers,
            known,
            listed,
            per_dir,
            walk,
            ..
        } = i;
        let db = db.as_ref().expect("opened above");
        if known.is_none() {
            let k = db.read(b, indexed)?;
            per_dir.clear();
            for r in k.values() {
                *per_dir.entry(parent_of(&r.path)).or_default() += 1;
            }
            *known = Some(k);
        }
        let known_map = known.as_mut().expect("loaded above");
        let walked = roots.walk(b, walk);
        let found = &walked.fresh;
        let todo: Vec<&Found> = found
            .iter()
            .filter(|f| {
                f.size <= MAX_FILE
                    && !known_map
                        .get(f.path.to_string_lossy().as_ref())
                        .is_some_and(|r| r.size == f.size && r.mtime == f.mtime)
            })
            .collect();
        // what is known in the folders read, against what was found there; and every folder known is still there
        let mut matched: HashMap<&Path, usize> = HashMap::new();
        for f in found {
            if known_map.contains_key(f.path.to_string_lossy().as_ref())
                && let Some(d) = f.path.parent()
            {
                *matched.entry(d).or_default() += 1;
            }
        }
        let steady = per_dir.iter().all(|(d, n)| {
            walked.cached.contains(d)
                || (walked.read.contains(d) && matched.get(d.as_path()).copied().unwrap_or(0) == *n)
        });
        if todo.is_empty() && steady && *listed {
            return Ok((known_map.len() as u64, false, None));
        }
        let paths: HashSet<&Path> = found.iter().map(|f| f.path.as_path()).collect();
        let gone: Vec<Indexed> = known_map
            .values()
            .filter(|k| {
                let path = Path::new(&k.path);
                let dir = path.parent().unwrap_or(path);
                if walked.cached.contains(dir) {
                    false
                } else if walked.read.contains(dir) {
                    !paths.contains(path)
                } else {
                    true
                }
            })
            .cloned()
            .collect();
        // the gone sessions leave the index in one transaction of the store thread
        if !gone.is_empty() {
            let keys: Vec<String> = gone.iter().map(|k| k.key.clone()).collect();
            db.write(b, move |c| {
                for k in &keys {
                    drop_session(c, k)?;
                }
                Ok(())
            })?;
            for k in &gone {
                known_map.remove(&k.path);
                let d = parent_of(&k.path);
                if let Some(n) = per_dir.get_mut(&d) {
                    *n -= 1;
                    if *n == 0 {
                        per_dir.remove(&d);
                    }
                }
            }
        }
        // the files are read here (the transcripts are the scan's), BATCH of them at a time; the batch is indexed in one
        // transaction of the store thread, and what the scan knows follows the commit, so a batch that fails leaves the
        // known rows as the index has them
        for chunk in todo.chunks(BATCH) {
            let mut items: Vec<Item> = Vec::new();
            for f in chunk {
                let path = f.path.to_string_lossy().into_owned();
                let row = known_map.get(&path).cloned();
                // a file read before and grown since reads on from its offset with the reader kept, else whole
                let mut reader = None;
                if let Some(r) = &row
                    && f.size >= r.size
                    && let Some(n) = readers
                        .iter()
                        .position(|(p, rd)| *p == f.path && rd.offset() == r.off)
                {
                    reader = Some(readers.remove(n).1);
                }
                let fresh = reader.is_none();
                let mut rd = reader.unwrap_or_else(|| Reader::new(f.provider));
                self.reads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if let Err(e) = read_into(b, &mut rd, f) {
                    tracing::debug!("past sessions: {}: {e}", f.path.display());
                    continue;
                }
                let old_entries = if fresh {
                    0
                } else {
                    row.as_ref().map_or(0, |r| r.entries)
                };
                items.push(Item {
                    found: (*f).clone(),
                    rd,
                    row,
                    old_entries,
                });
            }
            let done = db.write(b, move |c| {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    let put = index_one(c, &it.found, &it.rd, it.row.as_ref(), it.old_entries)?;
                    out.push((it.found.path, it.rd, put));
                }
                Ok(out)
            })?;
            for (path, rd, put) in done {
                readers.push((path, rd));
                if readers.len() > READERS {
                    readers.remove(0);
                }
                let d = parent_of(&put.path);
                if known_map.insert(put.path.clone(), put).is_none() {
                    *per_dir.entry(d).or_default() += 1;
                }
            }
        }
        let list = db.read(b, list_of)?;
        let n = known_map.len() as u64;
        *listed = true;
        Ok((n, true, Some(list)))
    }

    /// A read-only connection on the index, none when it is not there (nothing was scanned yet, or past sessions are
    /// off). It never waits for a scan: SQLite readers do not block on the writer.
    fn reader(&self, b: &saman::Blocking) -> villa::Result<Option<Connection>> {
        let Some(path) = lock(&self.cfg).db_path.clone() else {
            return Ok(None);
        };
        if !eitri::fs::present(b, &path) {
            return Ok(None);
        }
        let spec = urdr::StoreSpec {
            path: path.clone(),
            mode: urdr::Mode::ReadOnly {
                readers: urdr::READERS,
            },
            must_exist: false,
            schema: None,
        };
        urdr::open_store(b, &spec)
            .map(Some)
            .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))
    }

    /// The CLIs whose files read with a share of lines this build does not know: per provider, how many files had at
    /// least `DRIFT_PCT` percent unknown lines over at least `DRIFT_LINES` lines, and the share over those files.
    pub fn drift(&self, b: &saman::Blocking) -> villa::Result<Vec<PastDrift>> {
        let Some(db) = self.reader(b)? else {
            return Ok(Vec::new());
        };
        let mut st = db
            .prepare(
                "select provider, count(*), sum(unknown), sum(lines) from session
                 where lines >= ?1 and unknown * 100 >= lines * ?2 group by provider order by provider",
            ).map_err(|e| villa::Error::invalid(e.to_string()))?;
        let rows = st
            .query_map((DRIFT_LINES, DRIFT_PCT), |r| {
                let provider: String = r.get(0)?;
                let (unknown, lines): (i64, i64) = (r.get(2)?, r.get(3)?);
                Ok(PastDrift {
                    program: program_of(Provider::from_name(&provider).unwrap_or(Provider::Claude)),
                    files: r.get::<_, i64>(1)? as u64,
                    unknown_pct: (unknown * 100 / lines.max(1)) as u64,
                })
            })
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        rows.collect::<Result<_, _>>()
            .map_err(|e| villa::Error::invalid(e.to_string()))
    }

    /// The bytes of each conversation's file, by `WORD:ID`; none before an index.
    pub fn sizes(&self, b: &saman::Blocking) -> villa::Result<HashMap<String, u64>> {
        let Some(db) = self.reader(b)? else {
            return Ok(HashMap::new());
        };
        sizes_of(&db).map_err(|e| villa::Error::invalid(e.to_string()))
    }

    /// The sessions whose title or transcript hold every word of QUERY, best first; with no word, every session of the
    /// list, the newest first.
    pub fn search(&self, b: &saman::Blocking, query: &str) -> villa::Result<Vec<PastHit>> {
        if query.trim().is_empty() {
            let all = self.sessions().into_iter();
            return Ok(all
                .map(|session| PastHit {
                    session,
                    snippet: String::new(),
                })
                .collect());
        }
        let Some(db) = self.reader(b)? else {
            return Ok(Vec::new());
        };
        search_in(&db, query)
    }

    /// The session PROVIDER:ID as the list has it, and its file.
    pub fn find(
        &self,
        b: &saman::Blocking,
        p: Provider,
        id: &str,
    ) -> villa::Result<(PastSession, PathBuf)> {
        let db = self
            .reader(b)?
            .ok_or_else(|| villa::Error::invalid("no past sessions are indexed"))?;
        let key = format!("{}:{id}", p.name());
        let mut st = db
            .prepare("select path from session where key = ?1")
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        let path: String = st
            .query_row([&key], |r| r.get(0))
            .map_err(|_| villa::Error::invalid(format!("no past session {key}")))?;
        let s = lock(&self.list)
            .iter()
            .find(|s| s.program.word == p.name() && s.id == id)
            .cloned()
            .ok_or_else(|| villa::Error::invalid(format!("no past session {key}")))?;
        Ok((s, PathBuf::from(path)))
    }
}

/// The bytes of each conversation's file as it was indexed, by `WORD:ID`.
fn sizes_of(db: &Connection) -> urdr::Result<HashMap<String, u64>> {
    let mut st = db.prepare("select key, size from session")?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn indexed(db: &Connection) -> urdr::Result<HashMap<String, Indexed>> {
    let mut st = db.prepare("select key, path, size, mtime, off, entries from session")?;
    let rows = st.query_map([], |r| {
        Ok(Indexed {
            key: r.get(0)?,
            path: r.get(1)?,
            size: r.get::<_, i64>(2)? as u64,
            mtime: r.get(3)?,
            off: r.get::<_, i64>(4)? as u64,
            entries: r.get::<_, i64>(5)? as u64,
        })
    })?;
    let mut out = HashMap::new();
    for r in rows {
        let r = r?;
        out.insert(r.path.clone(), r);
    }
    Ok(out)
}

fn drop_session(tx: &Connection, key: &str) -> urdr::Result<()> {
    tx.execute("delete from session where key = ?1", [key])?;
    tx.execute("delete from turn where key = ?1", [key])?;
    Ok(())
}

/// F's bytes from RD's offset on, fed to RD.
fn read_into(b: &saman::Blocking, rd: &mut Reader, f: &Found) -> std::io::Result<()> {
    let mut file = open_ro(b, &f.path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    file.seek(SeekFrom::Start(rd.offset()))?;
    let mut tail = Vec::new();
    file.take(MAX_FILE).read_to_end(&mut tail)?;
    rd.feed(&tail);
    Ok(())
}

/// The entries of PROVIDER's whole session file at PATH, a finished one: as its reader makes them.
pub fn entries_at(
    b: &saman::Blocking,
    provider: Provider,
    path: &Path,
) -> std::io::Result<Vec<Value>> {
    let mut bytes = Vec::new();
    open_ro(b, path)?.take(MAX_FILE).read_to_end(&mut bytes)?;
    Ok(minni::parse_whole(provider, &bytes).into_entries())
}

/// A conversation as a kept folder of the hub (`agent-files/SID`) holds it.
pub struct KeptTalk {
    pub provider: Provider,
    pub file: PathBuf,
    pub id: String,
    pub title: String,
    pub cwd: Option<String>,
}

/// The conversation in the kept folder DIR, from the newest of its files (a fork is newer than what it was made from).
pub fn kept_talk(b: &saman::Blocking, dir: &Path) -> Option<KeptTalk> {
    let mut newest: Option<(std::time::SystemTime, Provider, PathBuf)> = None;
    let places = [
        ("claude-project", Provider::Claude),
        ("login/sessions", Provider::Codex),
    ];
    for (own, provider) in places {
        let mut left = vec![dir.join(own)];
        while let Some(d) = left.pop() {
            let Ok(rd) = eitri::fs::read_dir(b, &d) else {
                continue;
            };
            for e in rd.flatten() {
                let Ok(kind) = e.file_type() else {
                    continue;
                };
                let path = e.path();
                if kind.is_dir() && e.file_name() != "subagents" {
                    left.push(path);
                } else if kind.is_file()
                    && path.extension().is_some_and(|x| x == "jsonl")
                    && let Ok(at) = eitri::fs::symlink_metadata(b, &path).and_then(|m| m.modified())
                    && newest.as_ref().is_none_or(|(n, ..)| at > *n)
                {
                    newest = Some((at, provider, path));
                }
            }
        }
    }
    let (_, provider, file) = newest?;
    let mut bytes = Vec::new();
    open_ro(b, &file)
        .ok()?
        .take(MAX_FILE)
        .read_to_end(&mut bytes)
        .ok()?;
    let meta = minni::parse_whole(provider, &bytes).meta();
    let id = meta
        .id
        .or_else(|| file.file_stem().map(|s| s.to_string_lossy().into_owned()))?;
    let title = meta
        .title
        .as_deref()
        .map(crate::transcript::redact)
        .unwrap_or_else(|| "(untitled)".into());
    Some(KeptTalk {
        provider,
        file,
        id,
        title,
        cwd: meta.cwd,
    })
}

/// Who answered in the conversation in the file at PATH, as far as it says.
pub fn services_at(
    b: &saman::Blocking,
    provider: Provider,
    path: &Path,
) -> std::io::Result<BTreeSet<String>> {
    let mut bytes = Vec::new();
    open_ro(b, path)?.take(MAX_FILE).read_to_end(&mut bytes)?;
    Ok(minni::parse_whole(provider, &bytes).services().clone())
}

/// F's session (read into RD) put in the index: its row, and its turns' text from OLD_ENTRIES on (all of them again
/// when the reader started over).
fn index_one(
    tx: &Connection,
    f: &Found,
    rd: &Reader,
    row: Option<&Indexed>,
    old_entries: u64,
) -> urdr::Result<Indexed> {
    let meta = rd.meta();
    let sid = meta.id.clone().unwrap_or_else(|| {
        f.path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let key = format!("{}:{sid}", f.provider.name());
    let entries = rd.entries();
    // a file grows by lines that make no entry too: then nothing is new, and nothing is written again (a session has
    // thousands of turns, and taking them out reads the whole index)
    let again = old_entries == 0
        || (entries.len() as u64) < old_entries
        || row.is_some_and(|r| r.key != key);
    if let Some(r) = row
        && (r.key != key || again)
    {
        drop_session(tx, &r.key)?;
    }
    if again {
        drop_session(tx, &key)?;
    }
    let from = if again { 0 } else { old_entries as usize };
    for (idx, e) in entries.iter().enumerate().skip(from) {
        if let Some(t) = index_text(e) {
            tx.execute(
                "insert into turn (key, idx, text) values (?1, ?2, ?3)",
                (&key, idx as i64, &t),
            )?;
        }
    }
    let title = meta
        .title
        .as_deref()
        .map(crate::transcript::redact)
        .unwrap_or_else(|| "(untitled)".into());
    tx.execute(
        "insert into session (key, provider, sid, path, cwd, title, branch, started, updated, turns, size, mtime, off,
           entries, lines, unknown, by_program)
           values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
         on conflict(key) do update set path = ?4, cwd = ?5, title = ?6, branch = ?7, started = ?8, updated = ?9,
           turns = ?10, size = ?11, mtime = ?12, off = ?13, entries = ?14, lines = ?15,
           unknown = ?16, by_program = ?17",
        urdr::sql::params![
            &key,
            f.provider.name(),
            &sid,
            f.path.to_string_lossy().as_ref(),
            meta.cwd.as_deref(),
            &title,
            meta.branch.as_deref(),
            meta.started.as_deref(),
            meta.updated.as_deref(),
            i64::from(meta.turns),
            f.size as i64,
            f.mtime,
            rd.offset() as i64,
            entries.len() as i64,
            rd.lines() as i64,
            rd.unknown() as i64,
            meta.by_program,
        ],
    )?;
    Ok(Indexed {
        key,
        path: f.path.to_string_lossy().into_owned(),
        size: f.size,
        mtime: f.mtime,
        off: rd.offset(),
        entries: entries.len() as u64,
    })
}

const COLUMNS: &str = "provider, sid, title, cwd, branch, started, updated, turns, by_program";

fn session_of(r: &urdr::sql::Row<'_>) -> urdr::sql::Result<PastSession> {
    let provider: String = r.get(0)?;
    Ok(PastSession {
        program: program_of(Provider::from_name(&provider).unwrap_or(Provider::Claude)),
        id: r.get(1)?,
        title: r.get(2)?,
        cwd: r.get(3)?,
        branch: r.get(4)?,
        started: r.get(5)?,
        updated: r.get(6)?,
        turns: r.get::<_, i64>(7)? as u64,
        by_program: r.get(8)?,
        live: None,
    })
}

fn list_of(db: &Connection) -> urdr::Result<Vec<PastSession>> {
    let mut st = db.prepare(&format!(
        "select {COLUMNS} from session order by coalesce(updated, '') desc limit {LIST}"
    ))?;
    let rows = st.query_map([], session_of)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// QUERY as an FTS5 match: every word as a phrase (quotes doubled), the last one a prefix.  None when it has no word.
pub fn fts_query(query: &str) -> Option<String> {
    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    let last = words.len().checked_sub(1)?;
    Some(
        words
            .iter()
            .enumerate()
            .map(|(n, w)| {
                if n == last {
                    format!("{w}*")
                } else {
                    w.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn search_in(db: &Connection, query: &str) -> villa::Result<Vec<PastHit>> {
    let Some(q) = fts_query(query) else {
        return Ok(Vec::new());
    };
    let mut hits: Vec<PastHit> = Vec::new();
    let mut seen = BTreeSet::new();
    // a title that holds the query comes first
    let like = format!("%{}%", query.trim().replace(['%', '_', '\\'], ""));
    let mut st = db
        .prepare(&format!(
            "select {COLUMNS} from session where title like ?1 order by coalesce(updated, '') desc limit 200"
        ))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    for s in st
        .query_map([&like], session_of)
        .map_err(|e| villa::Error::invalid(e.to_string()))?
        .flatten()
    {
        if seen.insert((s.program.word.clone(), s.id.clone())) {
            let snippet = s.title.clone();
            hits.push(PastHit {
                session: s,
                snippet,
            });
        }
    }
    let cols = COLUMNS
        .split(", ")
        .map(|c| format!("s.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut st = db
        .prepare(&format!(
            "select {cols}, snippet(turn, 2, '', '', '…', 16) from turn join session s on s.key = turn.key
             where turn match ?1 order by rank limit 400"
        ))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let rows = st
        .query_map([&q], |r| Ok((session_of(r)?, r.get::<_, String>(9)?)))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    for (s, snippet) in rows.flatten() {
        if hits.len() >= 50 {
            break;
        }
        if seen.insert((s.program.word.clone(), s.id.clone())) {
            hits.push(PastHit {
                session: s,
                snippet,
            });
        }
    }
    Ok(hits)
}

/// A past session's file for tests, here and in the hub's (invented content).
#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    use serde_json::json;

    /// Claude Code's two lines of session ID, in CWD, where the user said SAID.
    pub fn claude_lines(id: &str, cwd: &str, said: &str) -> String {
        format!(
            "{}\n{}\n",
            json!({"type":"user","uuid":"u1","sessionId":id,"cwd":cwd,"gitBranch":"main","timestamp":"2026-11-01T10:00:00Z",
                   "message":{"role":"user","content":said}}),
            json!({"type":"assistant","uuid":"u2","sessionId":id,"timestamp":"2026-11-01T10:00:05Z",
                   "message":{"role":"assistant","model":"claude-test","content":[{"type":"text","text":"Counting the apples."}]}}),
        )
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod schema_chain {
    urdr::schema_tests!(super::SCHEMA_CHAIN);
}
