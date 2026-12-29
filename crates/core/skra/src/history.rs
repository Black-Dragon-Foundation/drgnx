//! The older changes of files (docs/develop/history.md): what the journals held of saved text, moved into packs under
//! `<state>/text-history/files/<doc>/` before the journal's segments go, so that undo reaches back through saves and
//! restarts.
//!
//! One owner for the process: [`History`] is a handle to one thread with one queue. Only that thread writes the folder,
//! and it holds the folder's lock; a second program gets no lock, writes nothing, and leaves its segments. The journal
//! stays the one remover of its segments: it asks the owner to take their records and removes them only when the owner
//! says that they are on the disk. A reader reads the files with no lock: each pack is replaced whole.

use std::collections::{BTreeMap, HashSet};
use std::fs::{Permissions, TryLockError};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use crate::event::{Event, EventId, Reader, Record, decode, encode, put_bytes, put_var};
use crate::frame::{frame, unframe};
use crate::journal::now_ms;
use crate::step::{Step, StepEdit, StepKind, decode_step, encode_step};

/// What stands in a pack for each character of a secret text. The side of the change has its secret bit too.
pub const MASK: char = '\0';

/// A change of more bytes than this is not kept.
pub const CHANGE_BYTES: usize = 1 << 20;

/// Why nothing was kept of a time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// The user paused the history.
    Paused,
    /// The history is off for this file or project.
    Off,
    /// A change was larger than [`CHANGE_BYTES`].
    TooLarge,
    /// The saved text holds a secret.
    Secret,
}

impl Why {
    fn wire(self) -> u8 {
        match self {
            Why::Paused => 0,
            Why::Off => 1,
            Why::TooLarge => 2,
            Why::Secret => 3,
        }
    }

    fn of_wire(v: u8) -> Option<Why> {
        Some(match v {
            0 => Why::Paused,
            1 => Why::Off,
            2 => Why::TooLarge,
            3 => Why::Secret,
            _ => return None,
        })
    }
}

/// One record of a file's history, the oldest first.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Entry {
    /// What one key press or one command did.
    Step(Step),
    /// A change that another writer made, as the hub sent it.
    Other(Event),
    /// A save: the file has the text with `hash`. `branch`: the branch of git, or the commit when it is detached.
    Saved {
        time_ms: u64,
        hash: [u8; 32],
        branch: Option<String>,
    },
    /// The file got another text from the disk, on `branch`. The step that takes it follows.
    Moved {
        time_ms: u64,
        hash: [u8; 32],
        branch: Option<String>,
    },
    /// What the steps that follow were made on.
    Base {
        time_ms: u64,
        hash: [u8; 32],
        branch: Option<String>,
    },
    /// Changes that were not kept.
    Gap { time_ms: u64, why: Why },
}

impl Entry {
    pub fn time_ms(&self) -> u64 {
        match self {
            Entry::Step(s) => s.time_ms,
            Entry::Other(e) => e.time_ms,
            Entry::Saved { time_ms, .. }
            | Entry::Moved { time_ms, .. }
            | Entry::Base { time_ms, .. }
            | Entry::Gap { time_ms, .. } => *time_ms,
        }
    }

    fn put(&self, out: &mut Vec<u8>) {
        let mut p = Vec::new();
        let state = |p: &mut Vec<u8>, tag, time: &u64, hash: &[u8; 32], branch: &Option<String>| {
            p.push(tag);
            put_var(p, *time);
            p.extend_from_slice(hash);
            p.push(u8::from(branch.is_some()));
            put_bytes(p, branch.as_deref().unwrap_or_default().as_bytes());
        };
        match self {
            Entry::Step(s) => {
                p.push(1);
                encode_step(s, &mut p);
            }
            Entry::Other(e) => {
                p.push(2);
                encode(&Record::Event(e.clone()), &mut p);
            }
            Entry::Saved {
                time_ms,
                hash,
                branch,
            } => state(&mut p, 3, time_ms, hash, branch),
            Entry::Moved {
                time_ms,
                hash,
                branch,
            } => state(&mut p, 4, time_ms, hash, branch),
            Entry::Base {
                time_ms,
                hash,
                branch,
            } => state(&mut p, 5, time_ms, hash, branch),
            Entry::Gap { time_ms, why } => {
                p.push(6);
                put_var(&mut p, *time_ms);
                p.push(why.wire());
            }
        }
        frame(&p, out);
    }

    fn get(p: &[u8]) -> Option<Entry> {
        let (&tag, rest) = p.split_first()?;
        let mut r = Reader::new(rest);
        Some(match tag {
            1 => Entry::Step(decode_step(&mut r)?),
            2 => match decode(rest).ok()? {
                Record::Event(e) => Entry::Other(e),
                _ => return None,
            },
            3..=5 => {
                let time_ms = r.var()?;
                let hash = r.take(32)?.try_into().ok()?;
                let has = r.u8()? != 0;
                let name = String::from_utf8(r.bytes()?).ok()?;
                let branch = has.then_some(name);
                match tag {
                    3 => Entry::Saved {
                        time_ms,
                        hash,
                        branch,
                    },
                    4 => Entry::Moved {
                        time_ms,
                        hash,
                        branch,
                    },
                    _ => Entry::Base {
                        time_ms,
                        hash,
                        branch,
                    },
                }
            }
            6 => Entry::Gap {
                time_ms: r.var()?,
                why: Why::of_wire(r.u8()?)?,
            },
            _ => return None,
        })
    }
}

/// The committed entries of journal records: what a save wrote. Typing that no save wrote stays out.
#[derive(Default)]
pub(crate) struct Committed {
    done: Vec<Entry>,
    /// Since the last save.
    pending: Vec<Entry>,
    saving: Option<SavingNow>,
}

/// The last `Saving` with no `Saved` after it.
struct SavingNow {
    upto: Option<EventId>,
    hash: [u8; 32],
    branch: Option<String>,
    time_ms: u64,
}

fn name_of(head: Option<&crate::event::Head>) -> Option<String> {
    head.and_then(|h| h.branch.clone().or_else(|| h.commit.clone()))
}

fn holds(e: &Entry, id: EventId) -> bool {
    match e {
        Entry::Step(s) => {
            s.first.writer == id.writer && (s.first.seq..=s.last().seq).contains(&id.seq)
        }
        Entry::Other(ev) => ev.id == id,
        _ => false,
    }
}

impl Committed {
    pub(crate) fn take(&mut self, record: Record) {
        match record {
            Record::Step(s) => self.pending.push(Entry::Step(s)),
            Record::Event(e) | Record::Applied(e) => self.pending.push(Entry::Other(e)),
            Record::Disk(d) => {
                let branch = name_of(d.head.as_ref());
                self.pending.push(Entry::Moved {
                    time_ms: d.time_ms,
                    hash: d.file,
                    branch: branch.clone(),
                });
                self.pending.extend(d.step.map(Entry::Step));
                if d.clean {
                    self.done.append(&mut self.pending);
                    self.done.push(Entry::Saved {
                        time_ms: d.time_ms,
                        hash: d.file,
                        branch,
                    });
                }
            }
            Record::Saving {
                upto,
                hash,
                head,
                time_ms,
                ..
            } => {
                self.saving = Some(SavingNow {
                    upto,
                    hash,
                    branch: name_of(head.as_ref()),
                    time_ms,
                });
            }
            Record::Saved { upto, .. } => {
                let at = upto.and_then(|id| self.pending.iter().rposition(|e| holds(e, id)));
                if let Some(i) = at {
                    self.done.extend(self.pending.drain(..=i));
                }
                if let Some(saving) = self.saving.take()
                    && saving.upto == upto
                {
                    self.done.push(Entry::Saved {
                        time_ms: saving.time_ms,
                        hash: saving.hash,
                        branch: saving.branch,
                    });
                }
            }
            // what was typed before it is in no later text
            Record::Base {
                hash,
                head,
                time_ms,
                ..
            } => {
                self.pending.clear();
                self.done.push(Entry::Base {
                    time_ms,
                    hash,
                    branch: name_of(head.as_ref()),
                });
            }
            Record::Whole(w) => {
                self.pending.clear();
                self.done.push(Entry::Base {
                    time_ms: w.time_ms,
                    hash: w.hash,
                    branch: name_of(w.head.as_ref()),
                });
            }
            _ => {}
        }
    }

    pub(crate) fn done(self) -> Vec<Entry> {
        self.done
    }
}

/// Joins two lists of entries: what `later` has of `first` again is left out. A crash between the write of a pack and the
/// removal of the segments leaves the same records in both.
fn join(first: &mut Vec<Entry>, later: Vec<Entry>) {
    let mut steps = HashSet::new();
    let mut others: HashSet<Vec<u8>> = HashSet::new();
    let key = |e: &Entry| {
        let mut b = Vec::new();
        e.put(&mut b);
        b
    };
    for e in first.iter() {
        match e {
            Entry::Step(s) => {
                steps.insert(s.first);
            }
            e => {
                others.insert(key(e));
            }
        }
    }
    for e in later {
        let new = match &e {
            Entry::Step(s) => steps.insert(s.first),
            e => others.insert(key(e)),
        };
        if new {
            first.push(e);
        }
    }
}

/// The limits of the history on the disk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    /// Changes older than this many days are removed.
    pub days: u64,
    /// The most bytes of all histories. One file takes a quarter of it at most.
    pub total: u64,
    /// A pack above this many bytes is closed, and the next changes start another one.
    pub pack: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            days: 90,
            total: 256 << 20,
            pack: 256 << 10,
        }
    }
}

/// Says of a file why nothing of it is kept, or none.
pub type Rule = Box<dyn Fn(&Path) -> Option<Why> + Send>;

/// What [`History::forget_text`] did.
#[derive(Default, Debug)]
pub struct Forgot {
    pub cleaned: usize,
    pub failed: Vec<(PathBuf, String)>,
}

/// What the journal gives of the segments that may go.
pub(crate) struct Take {
    pub doc: String,
    pub path: Option<PathBuf>,
    pub entries: Vec<Entry>,
    /// The saved text holds a secret.
    pub secret: bool,
}

enum Job {
    Take(Box<Take>, mpsc::Sender<bool>),
    ForgetText(String, mpsc::Sender<Forgot>),
    ForgetFile(PathBuf, mpsc::Sender<bool>),
    ForgetUnder(PathBuf, mpsc::Sender<bool>),
    Renamed(PathBuf, PathBuf, mpsc::Sender<bool>),
    Limits(Limits),
    Rule(Rule),
    End,
}

struct Shared {
    /// The folder `text-history`.
    dir: PathBuf,
    /// The folder of the journals whose segments it takes.
    journals: PathBuf,
    jobs: mpsc::Sender<Job>,
    /// Whether this program has the folder's lock.
    kept: AtomicBool,
    paused: AtomicBool,
    /// Why the last write failed, until one succeeds.
    trouble: Mutex<Option<String>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// The history owner of this process.
#[derive(Clone)]
pub struct History {
    shared: Arc<Shared>,
}

/// The owners of this process, by the folder of the journals that each takes from.
static OWNERS: Mutex<BTreeMap<PathBuf, History>> = Mutex::new(BTreeMap::new());

/// The owner that takes the segments of the journals in `root`.
pub(crate) fn of_journals(root: &Path) -> Option<History> {
    saman::lock(&OWNERS).get(root).cloned()
}

impl History {
    /// The owner of the folder `dir` (`<state>/text-history`) for the journals in `journals`. It answers when it has the
    /// folder's lock, or knows that it cannot have it.
    pub fn start(
        b: &saman::Blocking,
        dir: PathBuf,
        journals: PathBuf,
        limits: Limits,
    ) -> villa::Result<History> {
        let (jobs, todo) = mpsc::channel();
        let shared = Arc::new(Shared {
            dir: dir.clone(),
            journals: journals.clone(),
            jobs,
            kept: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            trouble: Mutex::new(None),
            thread: Mutex::new(None),
        });
        let (ready, is_ready) = mpsc::channel();
        let seen = Arc::clone(&shared);
        let thread = saman::spawn_thread("skra:history", move |b| {
            let lock = locked(b, &dir);
            seen.kept.store(lock.is_some(), Ordering::Release);
            ready.send(()).unwrap_or_default();
            let mut owner = Owner {
                dir,
                limits,
                rule: Box::new(|_| None),
                shared: seen,
            };
            if lock.is_some() {
                owner.sweep(b);
            }
            while let Ok(job) = saman::recv(b, &todo) {
                if !owner.run(b, job) {
                    break;
                }
            }
        })?;
        saman::lock(&shared.thread).replace(thread);
        saman::recv(b, &is_ready).unwrap_or_default();
        let history = History { shared };
        saman::lock(&OWNERS).insert(journals, history.clone());
        Ok(history)
    }

    /// Whether this program keeps history: false when another one has the folder.
    pub fn kept(&self) -> bool {
        self.shared.kept.load(Ordering::Acquire)
    }

    /// Why the history of a file could not be written the last time; none when the last write went.
    pub fn trouble(&self) -> Option<String> {
        saman::lock(&self.shared.trouble).clone()
    }

    /// Pauses the history until the program ends, or goes on: what is saved meanwhile is a gap.
    pub fn pause(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Release);
    }

    pub fn paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }

    pub fn set_limits(&self, limits: Limits) {
        drop(self.shared.jobs.send(Job::Limits(limits)));
    }

    /// Which files and projects keep nothing.
    pub fn set_rule(&self, rule: Rule) {
        drop(self.shared.jobs.send(Job::Rule(rule)));
    }

    fn ask<T>(&self, b: &saman::Blocking, job: impl FnOnce(mpsc::Sender<T>) -> Job) -> Option<T> {
        let (tell, told) = mpsc::channel();
        self.shared.jobs.send(job(tell)).ok()?;
        saman::recv(b, &told).ok()
    }

    /// Whether the entries are on the disk, or need not be: then their segments may go.
    pub(crate) fn take(&self, b: &saman::Blocking, take: Take) -> bool {
        self.ask(b, |t| Job::Take(Box::new(take), t))
            .unwrap_or(false)
    }

    /// Masks `text` in every pack: the characters are gone from the disk, and an undo stops where they were.
    pub fn forget_text(&self, b: &saman::Blocking, text: &str) -> Forgot {
        self.ask(b, |t| Job::ForgetText(text.to_owned(), t))
            .unwrap_or_default()
    }

    /// Removes the history of the file `path`.
    pub fn forget_file(&self, b: &saman::Blocking, path: &Path) -> bool {
        self.ask(b, |t| Job::ForgetFile(path.to_owned(), t))
            .unwrap_or(false)
    }

    /// Removes the histories of the files under `root`.
    pub fn forget_project(&self, b: &saman::Blocking, root: &Path) -> bool {
        self.ask(b, |t| Job::ForgetUnder(root.to_owned(), t))
            .unwrap_or(false)
    }

    /// The file `from` is now `to`: its history goes with it. A history that `to` had is set aside.
    pub fn renamed(&self, b: &saman::Blocking, from: &Path, to: &Path) -> bool {
        self.ask(b, |t| Job::Renamed(from.to_owned(), to.to_owned(), t))
            .unwrap_or(false)
    }

    /// Ends the thread after what is queued, and the lock goes.
    pub fn end(&self, b: &saman::Blocking) {
        saman::lock(&OWNERS).remove(&self.shared.journals);
        drop(self.shared.jobs.send(Job::End));
        if let Some(thread) = saman::lock(&self.shared.thread).take() {
            drop(saman::join(b, thread));
        }
    }

    /// The history of the file `path`, the oldest first: what the packs have, and what the journal under `journals` has
    /// of saved text. With it, how many days the history keeps, when changes before the first one were removed.
    pub fn read(
        &self,
        b: &saman::Blocking,
        path: &Path,
    ) -> villa::Result<(Vec<Entry>, Option<u64>)> {
        read(b, &self.shared.dir, &self.shared.journals, path)
    }

    /// The files that have a history in packs, for a view that asks for more files than the open ones.
    pub fn files(&self, b: &saman::Blocking) -> Vec<PathBuf> {
        let Ok(folders) = eitri::fs::read_dir(b, self.shared.dir.join("files")) else {
            return Vec::new();
        };
        folders
            .filter_map(|f| eitri::fs::read_to_string(b, f.ok()?.path().join(NAME)).ok())
            .map(PathBuf::from)
            .collect()
    }
}

/// The history of the file `path` for a document whose journals are in `journals`, when this process has an owner for
/// them ([`History::read`]).
pub fn read_for(
    b: &saman::Blocking,
    journals: &Path,
    path: &Path,
) -> Option<villa::Result<(Vec<Entry>, Option<u64>)>> {
    of_journals(journals).map(|history| history.read(b, path))
}

/// [`History::read`] with no owner: a reader needs no lock.
pub fn read(
    b: &saman::Blocking,
    dir: &Path,
    journals: &Path,
    path: &Path,
) -> villa::Result<(Vec<Entry>, Option<u64>)> {
    let doc = crate::journal::doc_id_of(path);
    let folder = dir.join("files").join(format!("{:016x}", doc.0));
    let mut entries = Vec::new();
    for (_, pack) in packs_in(b, &folder)? {
        join(&mut entries, pack_entries(b, &pack)?);
    }
    let mut committed = Committed::default();
    for record in crate::journal::records_of(b, journals, doc, |_| true)? {
        committed.take(record);
    }
    join(&mut entries, committed.done());
    let gone = match eitri::fs::read_to_string(b, folder.join(GONE)) {
        Ok(days) => days.trim().parse().ok(),
        Err(_) => None,
    };
    Ok((entries, gone))
}

const GONE: &str = "gone";
/// The file that says which file a folder is the history of.
const NAME: &str = "path";
const PACK: &str = ".pack";
/// The most bytes of one pack that a reader takes.
const MOST: u64 = 64 << 20;

fn locked(b: &saman::Blocking, dir: &Path) -> Option<eitri::LockFile> {
    lock_of(b, dir).ok().flatten()
}

/// The lock of the folder `dir`, which is made when it is not there; none when another program has it.
fn lock_of(b: &saman::Blocking, dir: &Path) -> villa::Result<Option<eitri::LockFile>> {
    eitri::fs::create_dir_all(b, dir.join("files"))?;
    eitri::fs::set_permissions(b, dir, Permissions::from_mode(0o700))?;
    let lock = eitri::open_lock(b, &dir.join("lock"), 0o600)?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// The packs of a file's folder, by number (a missing folder has none).
fn packs_in(b: &saman::Blocking, folder: &Path) -> villa::Result<Vec<(u32, PathBuf)>> {
    let dir = match eitri::fs::read_dir(b, folder) {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut packs = Vec::new();
    for entry in dir {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if let Some(no) = name.strip_suffix(PACK).and_then(|n| n.parse().ok()) {
            packs.push((no, path));
        }
    }
    packs.sort_unstable_by_key(|(no, _)| *no);
    Ok(packs)
}

fn pack_entries(b: &saman::Blocking, path: &Path) -> villa::Result<Vec<Entry>> {
    let bytes = match eitri::fs::read_capped(b, path, MOST) {
        Ok(bytes) => bytes,
        // removed by the owner since the folder was listed
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut at = 0;
    let mut entries = Vec::new();
    while let Some((payload, n)) = unframe(&bytes[at..]) {
        let Some(entry) = Entry::get(payload) else {
            break;
        };
        entries.push(entry);
        at += n;
    }
    Ok(entries)
}

fn write_pack(b: &saman::Blocking, path: &Path, entries: &[Entry]) -> villa::Result<()> {
    let mut bytes = Vec::new();
    for e in entries {
        e.put(&mut bytes);
    }
    eitri::fs::write(b, path, bytes)?;
    Ok(eitri::fs::set_permissions(
        b,
        path,
        Permissions::from_mode(0o600),
    )?)
}

/// The places of the secret characters in the text after the entries, as ranges of characters.
type Masks = Vec<(usize, usize)>;

/// Writes MASK over every secret of `entries`, and follows the places of those that stay in the text.
struct Masker {
    at: Masks,
}

impl Masker {
    fn of(entries: &[Entry]) -> Masker {
        let mut m = Masker { at: Vec::new() };
        for e in entries {
            if let Entry::Step(s) = e {
                let secret: Vec<bool> = s.edits.iter().map(|e| e.secret.1).collect();
                m.follow(&s.edits, &secret);
            }
        }
        m
    }

    fn holds(&self, at: usize) -> bool {
        self.at.iter().any(|(from, to)| (*from..*to).contains(&at))
    }

    /// The places after the step with `edits` (from the last to the first); `secret[i]`: what edit `i` puts in is one.
    fn follow(&mut self, edits: &[StepEdit], secret: &[bool]) {
        let mut chars: Vec<(usize, usize)> = std::mem::take(&mut self.at);
        for (e, secret) in edits.iter().zip(secret) {
            let (del, ins) = (e.del.chars().count(), e.ins.chars().count());
            let end = e.at + del;
            let mut next = Vec::with_capacity(chars.len() + 1);
            for (from, to) in chars {
                if to <= e.at {
                    next.push((from, to));
                    continue;
                }
                if from >= end {
                    next.push((from - del + ins, to - del + ins));
                    continue;
                }
                if from < e.at {
                    next.push((from, e.at));
                }
                if to > end {
                    next.push((e.at + ins, to - del + ins));
                }
            }
            if *secret && ins > 0 {
                next.push((e.at, e.at + ins));
            }
            chars = next;
        }
        self.at = chars;
    }

    fn step(&mut self, step: &mut Step, ins_secret: bool) {
        let mut secret = Vec::with_capacity(step.edits.len());
        for e in &mut step.edits {
            if e.secret.0 || stig::secret::content(e.del.as_bytes()) {
                e.secret.0 = !e.del.is_empty();
                e.del = e.del.chars().map(|_| MASK).collect();
            } else if (0..e.del.chars().count()).any(|i| self.holds(e.at + i)) {
                e.secret.0 = true;
                e.del = e
                    .del
                    .chars()
                    .enumerate()
                    .map(|(i, c)| if self.holds(e.at + i) { MASK } else { c })
                    .collect();
            }
            let hit = ins_secret || e.secret.1 || stig::secret::content(e.ins.as_bytes());
            secret.push(hit && !e.ins.is_empty());
        }
        self.follow(&step.edits, &secret);
        for (e, hit) in step.edits.iter_mut().zip(secret) {
            if hit {
                e.secret.1 = true;
                e.ins = e.ins.chars().map(|_| MASK).collect();
            }
        }
    }
}

/// The steps that are one run of typing, by their place in `entries`.
fn runs(entries: &[Entry]) -> Vec<Vec<usize>> {
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let Entry::Step(s) = e else {
            continue;
        };
        match (&s.kind, runs.last_mut()) {
            (StepKind::Typed { continues: true }, Some(run)) => run.push(i),
            _ => runs.push(vec![i]),
        }
    }
    runs
}

/// What the steps of a run put in, one after the other: a secret that was typed key by key shows only so.
fn typed(entries: &[Entry], run: &[usize]) -> String {
    run.iter()
        .filter_map(|&i| match &entries[i] {
            Entry::Step(s) => s.edits.last(),
            _ => None,
        })
        .map(|e| e.ins.as_str())
        .collect()
}

/// Masks the secrets of `new`, which follow `old`. A step that is too large becomes a gap.
fn masked(old: &[Entry], mut new: Vec<Entry>) -> Vec<Entry> {
    let secret_runs: HashSet<usize> = runs(&new)
        .into_iter()
        .filter(|run| stig::secret::content(typed(&new, run).as_bytes()))
        .flatten()
        .collect();
    let mut masker = Masker::of(old);
    for (i, e) in new.iter_mut().enumerate() {
        let Entry::Step(s) = e else {
            continue;
        };
        masker.step(s, secret_runs.contains(&i));
        if s.edits
            .iter()
            .map(|e| e.del.len() + e.ins.len())
            .sum::<usize>()
            > CHANGE_BYTES
        {
            *e = Entry::Gap {
                time_ms: s.time_ms,
                why: Why::TooLarge,
            };
        }
    }
    new
}

struct Owner {
    dir: PathBuf,
    limits: Limits,
    rule: Rule,
    shared: Arc<Shared>,
}

impl Owner {
    fn run(&mut self, b: &saman::Blocking, job: Job) -> bool {
        let kept = self.shared.kept.load(Ordering::Acquire);
        match job {
            Job::Take(take, tell) => {
                let done = kept && {
                    let wrote = self.take(b, *take);
                    self.said(&wrote);
                    wrote.is_ok()
                };
                tell.send(done).unwrap_or_default();
            }
            Job::ForgetText(text, tell) => {
                let mut out = Forgot::default();
                if kept && !text.is_empty() {
                    self.forget_text(b, &text, &mut out);
                }
                drop(tell.send(out));
            }
            Job::ForgetFile(path, tell) => {
                let done = kept && self.remove(b, &self.folder(&path)).is_ok();
                tell.send(done).unwrap_or_default();
            }
            Job::ForgetUnder(root, tell) => {
                let mut done = kept;
                for (folder, path) in self.files(b) {
                    if kept && path.is_some_and(|p| p.starts_with(&root)) {
                        done &= self.remove(b, &folder).is_ok();
                    }
                }
                tell.send(done).unwrap_or_default();
            }
            Job::Renamed(from, to, tell) => {
                let done = kept && self.renamed(b, &from, &to).is_ok();
                tell.send(done).unwrap_or_default();
            }
            Job::Limits(limits) => {
                self.limits = limits;
                if kept {
                    self.sweep(b);
                }
            }
            Job::Rule(rule) => self.rule = rule,
            Job::End => return false,
        }
        true
    }

    fn folder(&self, path: &Path) -> PathBuf {
        let doc = crate::journal::doc_id_of(path);
        self.dir.join("files").join(format!("{:016x}", doc.0))
    }

    /// Every file that has a history, with its path.
    fn files(&self, b: &saman::Blocking) -> Vec<(PathBuf, Option<PathBuf>)> {
        let Ok(dir) = eitri::fs::read_dir(b, self.dir.join("files")) else {
            return Vec::new();
        };
        dir.filter_map(Result::ok)
            .map(|entry| {
                let folder = entry.path();
                let path = eitri::fs::read(b, folder.join(NAME)).ok().map(|bytes| {
                    PathBuf::from(
                        <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes),
                    )
                });
                (folder, path)
            })
            .collect()
    }

    fn remove(&self, b: &saman::Blocking, folder: &Path) -> villa::Result<()> {
        match eitri::fs::remove_dir_all(b, folder) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn take(&mut self, b: &saman::Blocking, take: Take) -> villa::Result<()> {
        let Take {
            doc,
            path,
            entries,
            secret,
        } = take;
        let folder = self.dir.join("files").join(doc);
        // a text with no file has no history on the disk
        let Some(path) = path else {
            return Ok(());
        };
        let why = if self.shared.paused.load(Ordering::Acquire) {
            Some(Why::Paused)
        } else if secret {
            Some(Why::Secret)
        } else {
            (self.rule)(&path)
        };
        let packs = packs_in(b, &folder)?;
        let (mut no, last) = match packs.last() {
            Some((no, pack)) => (*no, pack_entries(b, pack)?),
            None => (1, Vec::new()),
        };
        let mut all = last.clone();
        join(&mut all, entries);
        let mut new = all.split_off(last.len());
        if let Some(why) = why {
            // nothing of the time is kept, and the list says so once
            let time_ms = new.last().map_or_else(now_ms, Entry::time_ms);
            let said = matches!(last.last(), Some(Entry::Gap { why: w, .. }) if *w == why);
            new = if new.is_empty() || said || packs.is_empty() {
                Vec::new()
            } else {
                vec![Entry::Gap { time_ms, why }]
            };
        }
        if new.is_empty() {
            return Ok(());
        }
        let new = masked(&last, new);
        eitri::fs::create_dir_all(b, &folder)?;
        eitri::fs::set_permissions(b, &folder, Permissions::from_mode(0o700))?;
        eitri::fs::write(
            b,
            folder.join(NAME),
            std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()),
        )?;
        let mut pack = last;
        let size: usize = pack.iter().chain(&new).map(size_of_entry).sum();
        if size as u64 > self.limits.pack && !pack.is_empty() {
            no += 1;
            pack = Vec::new();
        }
        pack.extend(new);
        write_pack(b, &folder.join(format!("{no:06}{PACK}")), &pack)?;
        self.limit_file(b, &folder)?;
        self.limit_all(b)
    }

    /// Removes the oldest packs of a file while they are too old or too many.
    fn limit_file(&self, b: &saman::Blocking, folder: &Path) -> villa::Result<()> {
        let old = now_ms().saturating_sub(self.limits.days.saturating_mul(86_400_000));
        let packs = packs_in(b, folder)?;
        let mut sizes = Vec::with_capacity(packs.len());
        for (_, pack) in &packs {
            sizes.push(eitri::fs::metadata(b, pack)?.len());
        }
        let mut total: u64 = sizes.iter().sum();
        for ((_, pack), size) in packs.iter().zip(sizes) {
            let newest = pack_entries(b, pack)?.iter().map(Entry::time_ms).max();
            let aged = newest.is_none_or(|t| t < old);
            if !aged && total <= self.limits.total / 4 {
                break;
            }
            eitri::fs::write(b, folder.join(GONE), self.limits.days.to_string())?;
            eitri::fs::remove_file(b, pack)?;
            total -= size;
        }
        Ok(())
    }

    /// Removes the oldest packs of all files while they take more than the limit.
    fn limit_all(&self, b: &saman::Blocking) -> villa::Result<()> {
        let mut total = 0;
        let mut packs = Vec::new();
        for (folder, _) in self.files(b) {
            for (no, pack) in packs_in(b, &folder)? {
                let meta = eitri::fs::metadata(b, &pack)?;
                total += meta.len();
                packs.push((meta.modified()?, no, meta.len(), pack, folder.clone()));
            }
        }
        packs.sort();
        for (_, _, size, pack, folder) in packs {
            if total <= self.limits.total {
                break;
            }
            eitri::fs::write(b, folder.join(GONE), self.limits.days.to_string())?;
            eitri::fs::remove_file(b, &pack)?;
            total -= size;
        }
        Ok(())
    }

    /// At the start and when the limits change.
    fn sweep(&mut self, b: &saman::Blocking) {
        for (folder, _) in self.files(b) {
            let trimmed = self.limit_file(b, &folder);
            self.said(&trimmed);
        }
        let trimmed = self.limit_all(b);
        self.said(&trimmed);
    }

    fn said(&self, did: &villa::Result<()>) {
        let trouble = did.as_ref().err().map(|e| e.message().to_owned());
        *saman::lock(&self.shared.trouble) = trouble;
    }

    fn forget_text(&self, b: &saman::Blocking, text: &str, out: &mut Forgot) {
        for (folder, path) in self.files(b) {
            let path = path.unwrap_or_else(|| folder.clone());
            match forget_in(b, &folder, text) {
                Ok(true) => out.cleaned += 1,
                Ok(false) => {}
                Err(e) => out.failed.push((path, e.message().to_owned())),
            }
        }
    }

    fn renamed(&self, b: &saman::Blocking, from: &Path, to: &Path) -> villa::Result<()> {
        let (old, new) = (self.folder(from), self.folder(to));
        if old == new || !eitri::fs::exists(b, &old)? {
            return Ok(());
        }
        if eitri::fs::exists(b, &new)? {
            let aside = new.with_extension(format!("older-{}", now_ms()));
            eitri::fs::rename(b, &new, aside)?;
        }
        eitri::fs::rename(b, &old, &new)?;
        eitri::fs::write(
            b,
            new.join(NAME),
            std::os::unix::ffi::OsStrExt::as_bytes(to.as_os_str()),
        )?;
        Ok(())
    }
}

fn size_of_entry(e: &Entry) -> usize {
    let mut b = Vec::new();
    e.put(&mut b);
    b.len()
}

/// Masks `text` in the packs of one file. A run of typing that has it is masked whole.
fn forget_in(b: &saman::Blocking, folder: &Path, text: &str) -> villa::Result<bool> {
    let mut cleaned = false;
    for (_, pack) in packs_in(b, folder)? {
        let mut entries = pack_entries(b, &pack)?;
        let in_runs: HashSet<usize> = runs(&entries)
            .into_iter()
            .filter(|run| typed(&entries, run).contains(text))
            .flatten()
            .collect();
        let mut hit = false;
        for (i, e) in entries.iter_mut().enumerate() {
            let Entry::Step(s) = e else {
                continue;
            };
            for edit in &mut s.edits {
                let mask = |t: &mut String, bit: &mut bool| {
                    *t = t.chars().map(|_| MASK).collect();
                    *bit = true;
                };
                if edit.del.contains(text) {
                    mask(&mut edit.del, &mut edit.secret.0);
                    hit = true;
                }
                if !edit.ins.is_empty() && (in_runs.contains(&i) || edit.ins.contains(text)) {
                    mask(&mut edit.ins, &mut edit.secret.1);
                    hit = true;
                }
            }
        }
        if hit {
            write_pack(b, &pack, &entries)?;
            cleaned = true;
        }
    }
    Ok(cleaned)
}
