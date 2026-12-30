//! The older changes of files (docs/develop/history.md): what the journals held of saved text, moved into packs under
//! `<state>/text-history/files/<doc>/` before the journal's segments go, so that undo reaches back through saves and
//! restarts.
//!
//! One owner for the process: [`History`] is a handle to one thread with one queue. Only that thread writes the folder,
//! and it holds the folder's lock; a second program gets no lock, writes nothing, and leaves its segments. The journal
//! stays the one remover of its segments: it asks the owner to take their records and removes them only when the owner
//! says that they are on the disk. A reader reads the files with no lock: each pack is replaced whole.

mod forget;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{Permissions, TryLockError};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use crate::event::{Event, EventId, Op, Reader, Record, decode, encode, put_bytes, put_var};
use crate::frame::{frame, unframe};
use crate::journal::{Journal, now_ms};
use crate::step::{Step, StepEdit, StepKind, decode_step, encode_step};

pub(crate) use self::forget::has;
pub use self::forget::{Damaged, FileWithText, Journals, Places, journals_with};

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
///
/// The records of all segments go in, also of those that stay: the save of a step can be in a later segment than the
/// step. Each entry knows whether its segment goes.
#[derive(Default)]
pub(crate) struct Committed {
    done: Vec<(bool, Entry)>,
    /// Since the last save.
    pending: Vec<(bool, Entry)>,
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
    /// Takes a record; `goes`: its segment goes.
    pub(crate) fn take(&mut self, record: Record, goes: bool) {
        match record {
            Record::Step(s) => self.pending.push((goes, Entry::Step(s))),
            Record::Event(e) | Record::Applied(e) => self.pending.push((goes, Entry::Other(e))),
            Record::Disk(d) => {
                let branch = name_of(d.head.as_ref());
                self.pending.push((
                    goes,
                    Entry::Moved {
                        time_ms: d.time_ms,
                        hash: d.file,
                        branch: branch.clone(),
                    },
                ));
                self.pending.extend(d.step.map(|s| (goes, Entry::Step(s))));
                if d.clean {
                    self.done.append(&mut self.pending);
                    let saved = Entry::Saved {
                        time_ms: d.time_ms,
                        hash: d.file,
                        branch,
                    };
                    self.done.push((goes, saved));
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
                let at = upto.and_then(|id| self.pending.iter().rposition(|(_, e)| holds(e, id)));
                if let Some(i) = at {
                    self.done.extend(self.pending.drain(..=i));
                }
                if let Some(saving) = self.saving.take()
                    && saving.upto == upto
                {
                    let saved = Entry::Saved {
                        time_ms: saving.time_ms,
                        hash: saving.hash,
                        branch: saving.branch,
                    };
                    self.done.push((goes, saved));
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
                let base = Entry::Base {
                    time_ms,
                    hash,
                    branch: name_of(head.as_ref()),
                };
                self.done.push((goes, base));
            }
            Record::Whole(w) => {
                self.pending.clear();
                let base = Entry::Base {
                    time_ms: w.time_ms,
                    hash: w.hash,
                    branch: name_of(w.head.as_ref()),
                };
                self.done.push((goes, base));
            }
            _ => {}
        }
    }

    /// The committed entries of the segments that go.
    pub(crate) fn done(self) -> Vec<Entry> {
        self.done
            .into_iter()
            .filter_map(|(goes, e)| goes.then_some(e))
            .collect()
    }

    /// [`Committed::done`], and after it what no save wrote.
    fn all(mut self) -> Vec<Entry> {
        self.done.append(&mut self.pending);
        self.done()
    }
}

/// Joins lists of entries: what was added before is left out. A crash between the write of a pack and the removal of the
/// segments leaves the same records in both.
#[derive(Default)]
struct Joined {
    steps: HashSet<EventId>,
    others: HashSet<Vec<u8>>,
}

impl Joined {
    /// What `later` has that is new goes to the end of `into`.
    fn add(&mut self, into: &mut Vec<Entry>, later: Vec<Entry>) {
        for e in later {
            let new = match &e {
                Entry::Step(s) => self.steps.insert(s.first),
                e => {
                    let mut bytes = Vec::new();
                    e.put(&mut bytes);
                    self.others.insert(bytes)
                }
            };
            if new {
                into.push(e);
            }
        }
    }
}

/// Why changes before the first one of a history are gone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gone {
    /// They were older than this many days.
    Days(u64),
    /// The history was at its size limit.
    Size,
}

impl Gone {
    fn word(self) -> String {
        match self {
            Gone::Days(days) => days.to_string(),
            Gone::Size => "size".to_owned(),
        }
    }

    fn of_word(word: &str) -> Option<Gone> {
        match word {
            "size" => Some(Gone::Size),
            days => days.parse().ok().map(Gone::Days),
        }
    }
}

/// What is kept of nothing: what was made from `from` to `to`, in the files under `under` (empty: every file). One for
/// each pause, for the last save of a file that keeps no history, and for what the user deleted. They are on the disk,
/// because the journals can give their records in a later run.
struct Cut {
    from: u64,
    /// `u64::MAX`: a pause that goes on.
    to: u64,
    why: Why,
    under: PathBuf,
}

impl Cut {
    fn holds(&self, path: &Path, time_ms: u64) -> bool {
        (self.under.as_os_str().is_empty() || path.starts_with(&self.under))
            && (self.from..=self.to).contains(&time_ms)
    }
}

fn cuts_in(b: &saman::Blocking, dir: &Path) -> villa::Result<Vec<Cut>> {
    let bytes = match eitri::fs::read_capped(b, dir.join(CUTS), MOST) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut at = 0;
    let mut cuts = Vec::new();
    while let Some((payload, n)) = unframe(&bytes[at..]) {
        let mut r = Reader::new(payload);
        let cut = (|| {
            Some(Cut {
                from: r.var()?,
                to: r.var()?,
                why: Why::of_wire(r.u8()?)?,
                under: PathBuf::from(
                    <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(r.bytes()?),
                ),
            })
        })();
        let Some(cut) = cut else { break };
        cuts.push(cut);
        at += n;
    }
    Ok(cuts)
}

/// Whether E has text that a change took out or put in.
fn is_change(e: &Entry) -> bool {
    matches!(e, Entry::Step(_) | Entry::Other(_))
}

/// `entries` of the file `path` without the text that `cuts` name. A gap stands where text is left out; `before`: the
/// history has text before the first entry, so also a gap at the start says something.
fn cut(cuts: &[Cut], path: &Path, entries: Vec<Entry>, before: bool) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
    let mut left = None;
    let mut text = before;
    for e in entries {
        let held = is_change(&e);
        let hit = cuts.iter().find(|c| held && c.holds(path, e.time_ms()));
        if let Some(cut) = hit {
            left = Some((e.time_ms(), cut.why));
            continue;
        }
        if let Some((time_ms, why)) = left.take()
            && text
        {
            out.push(Entry::Gap { time_ms, why });
        }
        text |= held;
        out.push(e);
    }
    if let Some((time_ms, why)) = left
        && text
    {
        out.push(Entry::Gap { time_ms, why });
    }
    out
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
    ForgetText(String, Option<HashSet<PathBuf>>, mpsc::Sender<Forgot>),
    ForgetFile(PathBuf, mpsc::Sender<bool>),
    ForgetUnder(PathBuf, mpsc::Sender<bool>),
    Renamed(PathBuf, PathBuf, mpsc::Sender<bool>),
    /// Whether the history pauses, and since when.
    Pause(bool, u64),
    /// The file was saved.
    Saved(PathBuf),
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
                cuts: Vec::new(),
                cuts_unsaved: false,
            };
            if lock.is_some() {
                owner.open(b);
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

    /// Pauses the history until the program ends, or goes on: nothing is kept of what is typed meanwhile.
    pub fn pause(&self, paused: bool) {
        if self.shared.paused.swap(paused, Ordering::AcqRel) != paused {
            drop(self.shared.jobs.send(Job::Pause(paused, now_ms())));
        }
    }

    /// The file `path` was saved: with a rule that keeps nothing of it, nothing that was typed up to now is kept, also
    /// when its segment is given later.
    pub(crate) fn saved(&self, path: &Path) {
        drop(self.shared.jobs.send(Job::Saved(path.to_owned())));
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
        self.forget_text_of(b, text, None)
    }

    /// [`History::forget_text`] in the packs of the files `of` only.
    pub fn forget_text_in(&self, b: &saman::Blocking, text: &str, of: &[PathBuf]) -> Forgot {
        self.forget_text_of(b, text, Some(of.iter().cloned().collect()))
    }

    fn forget_text_of(
        &self,
        b: &saman::Blocking,
        text: &str,
        of: Option<HashSet<PathBuf>>,
    ) -> Forgot {
        let done = self.ask(b, |t| Job::ForgetText(text.to_owned(), of, t));
        done.unwrap_or_else(|| Forgot {
            cleaned: 0,
            failed: vec![(self.shared.dir.clone(), "the history has ended".to_owned())],
        })
    }

    /// Which files have `text` in their older changes or in their journal. It changes nothing.
    pub fn find_text(&self, b: &saman::Blocking, text: &str) -> Places {
        forget::find(b, &self.shared.dir, &self.shared.journals, text)
    }

    /// Removes the history of the file `path`; nothing that was typed in it up to now comes back from a journal.
    pub fn forget_file(&self, b: &saman::Blocking, path: &Path) -> bool {
        self.ask(b, |t| Job::ForgetFile(path.to_owned(), t))
            .unwrap_or(false)
    }

    /// [`History::forget_file`] for every file under `root`.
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
    /// of saved text. With it, why changes before the first one are gone, when they were removed.
    pub fn read(
        &self,
        b: &saman::Blocking,
        path: &Path,
    ) -> villa::Result<(Vec<Entry>, Option<Gone>)> {
        read(b, &self.shared.dir, &self.shared.journals, path)
    }

    /// [`History::read`], and after it what no save wrote yet: all that the text of now is made of, when the journal of
    /// this process is on the disk ([`History::caught_up`]).
    pub fn read_now(
        &self,
        b: &saman::Blocking,
        path: &Path,
    ) -> villa::Result<(Vec<Entry>, Option<Gone>)> {
        let (dir, journals) = (&self.shared.dir, &self.shared.journals);
        read_of(b, dir, journals, path, Committed::all)
    }

    /// The history of the file `path` while the rule ([`History::set_rule`]) keeps nothing of it: what was kept before, and
    /// a gap for what the journal still has. The owner removes that at the next save, when the hub has the text; no reader
    /// shows it before. With nothing kept there is no entry.
    pub fn read_left_out(
        &self,
        b: &saman::Blocking,
        path: &Path,
    ) -> villa::Result<(Vec<Entry>, Option<Gone>)> {
        let (dir, journals) = (&self.shared.dir, &self.shared.journals);
        let (mut entries, gone) = read_of(b, dir, journals, path, |committed| {
            let last = committed.all().into_iter().rfind(is_change);
            let gap = last.map(|e| Entry::Gap {
                time_ms: e.time_ms(),
                why: Why::Off,
            });
            gap.into_iter().collect()
        })?;
        if !entries.iter().any(is_change) {
            entries.clear();
        }
        Ok((entries, gone))
    }

    /// The files that have a history, in packs or in their journal, for a view that asks for more files than the open
    /// ones. In the order of their paths.
    pub fn files(&self, b: &saman::Blocking) -> Vec<PathBuf> {
        let folders = eitri::fs::read_dir(b, self.shared.dir.join("files"))
            .into_iter()
            .flatten();
        let packs = folders
            .filter_map(|f| eitri::fs::read_to_string(b, f.ok()?.path().join(NAME)).ok())
            .map(PathBuf::from);
        let root = &self.shared.journals;
        let docs = Journal::documents(b, root).unwrap_or_default();
        let journals = docs
            .into_iter()
            .filter_map(|doc| Journal::file_of(b, root, doc));
        let all: BTreeSet<PathBuf> = packs.chain(journals).collect();
        all.into_iter().collect()
    }

    /// The text that the journal still has of the file `path`, which is not on the disk any more: with what was typed in
    /// it after its last save. None: the journal has no whole text.
    pub fn last_text(&self, b: &saman::Blocking, path: &Path) -> villa::Result<Option<Vec<u8>>> {
        let doc = crate::journal::doc_id_of(path);
        let journal = Journal::read_unsaved(b, &self.shared.journals, doc, &|_| Ok(false))?;
        Ok(journal.draft()?.map(|d| d.text))
    }

    /// Waits until a reader of the disk sees all that this process has given its journals so far.
    pub fn caught_up(&self, b: &saman::Blocking) -> villa::Result<()> {
        crate::syncer::flush(b)
    }
}

/// The history of the file `path` for a document whose journals are in `journals`, when this process has an owner for
/// them ([`History::read`]).
pub fn read_for(
    b: &saman::Blocking,
    journals: &Path,
    path: &Path,
) -> Option<villa::Result<(Vec<Entry>, Option<Gone>)>> {
    of_journals(journals).map(|history| history.read(b, path))
}

/// [`History::read`] with no owner: a reader needs no lock.
pub fn read(
    b: &saman::Blocking,
    dir: &Path,
    journals: &Path,
    path: &Path,
) -> villa::Result<(Vec<Entry>, Option<Gone>)> {
    read_of(b, dir, journals, path, Committed::done)
}

/// The history of the file `path`: the packs, and `of` the records of the journal.
fn read_of(
    b: &saman::Blocking,
    dir: &Path,
    journals: &Path,
    path: &Path,
    of: fn(Committed) -> Vec<Entry>,
) -> villa::Result<(Vec<Entry>, Option<Gone>)> {
    let doc = crate::journal::doc_id_of(path);
    let folder = dir.join("files").join(format!("{:016x}", doc.0));
    let mut joined = Joined::default();
    let mut entries = Vec::new();
    for (_, pack) in packs_in(b, &folder)? {
        joined.add(&mut entries, pack_entries(b, &pack)?);
    }
    let mut committed = Committed::default();
    for record in crate::journal::records_of(b, journals, doc, |_| true)? {
        committed.take(record, true);
    }
    let mut later = Vec::new();
    joined.add(&mut later, of(committed));
    let mut later = cut(&cuts_in(b, dir)?, path, later, !entries.is_empty());
    said_once(&entries, &mut later);
    entries.extend(later);
    // also what the journal gives, and what an older drgnx wrote in a pack
    let (_, entries, _) = masked(entries, Vec::new(), false);
    let gone = match eitri::fs::read_to_string(b, folder.join(GONE)) {
        Ok(word) => Gone::of_word(word.trim()),
        Err(_) => None,
    };
    Ok((entries, gone))
}

/// One gap says a time once: `new` follows `old`.
fn said_once(old: &[Entry], new: &mut Vec<Entry>) {
    let said = old
        .iter()
        .rev()
        .find(|e| !matches!(e, Entry::Saved { .. }))
        .and_then(|e| match e {
            Entry::Gap { why, .. } => Some(*why),
            _ => None,
        });
    if matches!(new.first(), Some(Entry::Gap { why, .. }) if said == Some(*why)) {
        new.remove(0);
    }
}

const GONE: &str = "gone";
/// The file of the cuts, beside `files`.
const CUTS: &str = "cuts";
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

/// The level of zstd that a pack is compressed with.
const LEVEL: i32 = 3;

/// The framed entries of the bytes of a pack. A pack is one zstd stream.
pub fn unpacked(bytes: &[u8]) -> villa::Result<Vec<u8>> {
    Ok(zstd::stream::decode_all(bytes)?)
}

/// The entries of the pack at `path`, as they are on the disk.
pub fn pack_entries(b: &saman::Blocking, path: &Path) -> villa::Result<Vec<Entry>> {
    let bytes = match eitri::fs::read_capped(b, path, MOST) {
        Ok(bytes) => bytes,
        // removed by the owner since the folder was listed
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let bytes = unpacked(&bytes)?;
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

/// A file of the history is replaced whole, for the user only: a crash leaves the old bytes or the new ones.
fn put_file(b: &saman::Blocking, path: &Path, bytes: &[u8]) -> villa::Result<()> {
    Ok(eitri::replace_file_mode(b, path, bytes, 0o600)?)
}

fn write_pack(b: &saman::Blocking, path: &Path, entries: &[Entry]) -> villa::Result<()> {
    let mut bytes = Vec::new();
    for e in entries {
        e.put(&mut bytes);
    }
    put_file(b, path, &zstd::bulk::compress(&bytes, LEVEL)?)
}

/// The places of the secret characters in the text after the entries, as ranges of characters.
type Masks = Vec<(usize, usize)>;

/// Writes MASK over every secret of `entries`, and follows the places of those that stay in the text.
struct Masker {
    at: Masks,
}

impl Masker {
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

/// How many entries of the packs before the new ones are looked at, at least: a secret that was typed key by key, with
/// saves between, begins that far back at most.
const BACK: usize = 512;
/// The most stretches of typed text that are followed at one time.
const STRETCHES: usize = 64;
/// The most characters before and after a change, in its line, that are looked at for a secret.
const SEEN: usize = 4096;
/// How far after a stretch a change still goes on with it, when a secret was not kept between them.
const REACH: usize = 64;

/// Text that changes put in one beside the other, at its place in the text of now: a secret that was typed key by key
/// shows only so, whatever saves and undo steps are between its keys.
struct Stretch {
    from: usize,
    /// Each character, and the entry that put it in.
    chars: Vec<(char, usize)>,
    /// A secret was not kept after it: what goes on with it is of the secret.
    cut: bool,
}

impl Stretch {
    fn end(&self) -> usize {
        self.from + self.chars.len()
    }
}

/// The changes of an entry: where, how many characters go, and what comes.
fn edits_of(e: &Entry) -> Vec<(usize, usize, &str)> {
    match e {
        Entry::Step(s) => s
            .edits
            .iter()
            .map(|e| (e.at, e.del.chars().count(), e.ins.as_str()))
            .collect(),
        Entry::Other(ev) => match &ev.op {
            Op::Insert { pos, text, .. } => vec![(*pos, 0, text.as_str())],
            Op::Delete { pos, len, .. } => vec![(*pos, *len, "")],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Makes one of the stretch `k` and those that touch it; gives its new place in `open`.
fn join(open: &mut Vec<Stretch>, mut k: usize) -> usize {
    loop {
        let (from, end) = (open[k].from, open[k].end());
        let near = |(j, s): (usize, &Stretch)| j != k && (s.from == end || s.end() == from);
        let Some(j) = open.iter().enumerate().position(near) else {
            return k;
        };
        let other = open.remove(j);
        k -= usize::from(j < k);
        let s = &mut open[k];
        s.cut |= other.cut;
        if other.from == end {
            s.chars.extend(other.chars);
        } else {
            s.from = other.from;
            s.chars.splice(0..0, other.chars);
        }
    }
}

/// The entries of `entries` that put a part of a line with a secret into the text. `dropped`: the entries from this one
/// on are of a text that holds a secret and are not kept, so the lines that they go on with are of it too.
fn of_secrets(entries: &[Entry], dropped: Option<usize>) -> HashSet<usize> {
    let flagged =
        |i: &usize| matches!(&entries[*i], Entry::Step(s) if s.edits.iter().any(|e| e.secret.1));
    let mut found: HashSet<usize> = runs(entries)
        .into_iter()
        .filter(|run| run.iter().any(flagged))
        .flatten()
        .collect();
    let mut open: Vec<Stretch> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        if matches!(
            e,
            Entry::Gap {
                why: Why::Secret,
                ..
            }
        ) {
            open.iter_mut().for_each(|s| s.cut = true);
            continue;
        }
        for (at, del, ins) in edits_of(e) {
            let added = ins.chars().count();
            let hit = open.iter().position(|s| {
                let reach = if s.cut { REACH } else { 0 };
                at >= s.from && at <= s.end() + reach
            });
            for (k, s) in open.iter_mut().enumerate() {
                if Some(k) == hit {
                    continue;
                }
                if s.from >= at + del {
                    s.from = s.from - del + added;
                } else if s.end() > at {
                    // only a change from before the stretch reaches into it
                    s.chars.drain(..(at + del - s.from).min(s.chars.len()));
                    s.from = at + added;
                }
            }
            let k = match hit {
                Some(k) => k,
                None if added == 0 => continue,
                None => {
                    if open.len() == STRETCHES {
                        open.remove(0);
                    }
                    open.push(Stretch {
                        from: at,
                        chars: Vec::new(),
                        cut: false,
                    });
                    open.len() - 1
                }
            };
            let s = &mut open[k];
            let off = (at - s.from).min(s.chars.len());
            let end = (off + del).min(s.chars.len());
            s.chars.splice(off..end, ins.chars().map(|c| (c, i)));
            let place = s.from + off;
            let k = join(&mut open, k);
            if added == 0 {
                continue;
            }
            let s = &mut open[k];
            let off = place - s.from;
            let back = s.chars[off.saturating_sub(SEEN)..off].iter().rev();
            let lo = off - back.take_while(|(c, _)| *c != '\n').count();
            let on = s.chars[off + added..].iter().take(SEEN);
            let hi = off + added + on.take_while(|(c, _)| *c != '\n').count();
            let line: String = s.chars[lo..hi].iter().map(|(c, _)| *c).collect();
            let goes_on = std::mem::take(&mut s.cut) && hi - lo > added;
            if goes_on
                || dropped.is_some_and(|from| i >= from)
                || stig::secret::content(line.as_bytes())
            {
                found.extend(s.chars[lo..hi].iter().map(|(_, entry)| *entry));
            }
        }
    }
    found
}

/// Masks the secrets of `new`, which follow `old`; `old` too, when a secret is complete only with `new`. `dropped`:
/// `new` is of a text that holds a secret and is not kept. A step of `new` that is too large becomes a gap. Whether
/// `old` changed comes first.
///
/// The one place that says what of a history is a secret: the owner asks it for what it writes into the packs, and each
/// reader for what it reads.
fn masked(old: Vec<Entry>, new: Vec<Entry>, dropped: bool) -> (bool, Vec<Entry>, Vec<Entry>) {
    let before = old.clone();
    let at = old.len();
    let mut all = old;
    all.extend(new);
    let secrets = of_secrets(&all, dropped.then_some(at));
    let mut masker = Masker { at: Vec::new() };
    for (i, e) in all.iter_mut().enumerate() {
        if let Entry::Other(ev) = e
            && let Op::Insert { text, .. } = &mut ev.op
            && (secrets.contains(&i) || stig::secret::content(text.as_bytes()))
        {
            *text = text.chars().map(|_| MASK).collect();
        }
        let Entry::Step(s) = e else {
            continue;
        };
        masker.step(s, secrets.contains(&i));
        let bytes: usize = s.edits.iter().map(|e| e.del.len() + e.ins.len()).sum();
        if i >= at && bytes > CHANGE_BYTES {
            *e = Entry::Gap {
                time_ms: s.time_ms,
                why: Why::TooLarge,
            };
        }
    }
    let new = all.split_off(at);
    (all != before, all, new)
}

struct Owner {
    dir: PathBuf,
    limits: Limits,
    rule: Rule,
    shared: Arc<Shared>,
    cuts: Vec<Cut>,
    /// The last write of the cuts failed.
    cuts_unsaved: bool,
}

impl Owner {
    /// What a run before this one left: a pause that was open ends now, and what a crash left of a write goes.
    fn open(&mut self, b: &saman::Blocking) {
        match cuts_in(b, &self.dir) {
            Ok(cuts) => self.cuts = cuts,
            Err(e) => self.said(&Err(e)),
        }
        if self.end_pauses(now_ms()) {
            self.save_cuts(b);
        }
        let mut folders = vec![self.dir.clone()];
        folders.extend(self.files(b).into_iter().map(|(folder, _)| folder));
        for folder in folders {
            let swept = eitri::sweep_temps(b, &folder).map(drop);
            self.said(&swept.map_err(villa::Error::from));
        }
        self.sweep(b);
    }

    fn end_pauses(&mut self, now: u64) -> bool {
        let mut some = false;
        for cut in self.cuts.iter_mut().filter(|c| c.to == u64::MAX) {
            cut.to = now;
            some = true;
        }
        some
    }

    fn save_cuts(&mut self, b: &saman::Blocking) {
        let mut bytes = Vec::new();
        for cut in &self.cuts {
            let mut p = Vec::new();
            put_var(&mut p, cut.from);
            put_var(&mut p, cut.to);
            p.push(cut.why.wire());
            put_bytes(
                &mut p,
                std::os::unix::ffi::OsStrExt::as_bytes(cut.under.as_os_str()),
            );
            frame(&p, &mut bytes);
        }
        let wrote = put_file(b, &self.dir.join(CUTS), &bytes);
        self.cuts_unsaved = wrote.is_err();
        self.said(&wrote);
    }

    /// Nothing that was made up to now in the files under `under` is kept.
    fn cut_up_to_now(&mut self, b: &saman::Blocking, why: Why, under: PathBuf) {
        let now = now_ms();
        let old = now.saturating_sub(self.limits.days.saturating_mul(86_400_000));
        self.cuts
            .retain(|c| c.to >= old && !(c.from == 0 && c.why == why && c.under == under));
        self.cuts.push(Cut {
            from: 0,
            to: now,
            why,
            under,
        });
        self.save_cuts(b);
    }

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
            Job::ForgetText(text, of, tell) => {
                let mut out = Forgot::default();
                if !kept {
                    let why = "another drgnx has the history";
                    out.failed.push((self.dir.clone(), why.to_owned()));
                } else if !text.is_empty() {
                    self.forget_text(b, &text, of.as_ref(), &mut out);
                }
                drop(tell.send(out));
            }
            Job::ForgetFile(path, tell) => {
                let done = kept && {
                    let folder = self.folder(&path);
                    let mut gone = self.remove(b, &folder).is_ok();
                    // what a rename set aside of this name goes too
                    for older in older_of(b, &folder) {
                        gone &= self.remove(b, &older).is_ok();
                    }
                    self.cut_up_to_now(b, Why::Off, path);
                    gone && !self.cuts_unsaved
                };
                tell.send(done).unwrap_or_default();
            }
            Job::ForgetUnder(root, tell) => {
                let done = kept && {
                    let mut gone = true;
                    for (folder, path) in self.files(b) {
                        if path.is_some_and(|p| p.starts_with(&root)) {
                            gone &= self.remove(b, &folder).is_ok();
                        }
                    }
                    self.cut_up_to_now(b, Why::Off, root);
                    gone && !self.cuts_unsaved
                };
                tell.send(done).unwrap_or_default();
            }
            Job::Renamed(from, to, tell) => {
                let done = kept && self.renamed(b, &from, &to).is_ok();
                tell.send(done).unwrap_or_default();
            }
            Job::Pause(on, at) => {
                if kept {
                    if !on {
                        self.end_pauses(at);
                    } else if !self.cuts.iter().any(|c| c.to == u64::MAX) {
                        self.cuts.push(Cut {
                            from: at,
                            to: u64::MAX,
                            why: Why::Paused,
                            under: PathBuf::new(),
                        });
                    }
                    self.save_cuts(b);
                }
            }
            Job::Saved(path) => {
                if kept && let Some(why) = (self.rule)(&path) {
                    self.cut_up_to_now(b, why, path);
                }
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
        // what a cut names must not come back in a later run: without the cuts on the disk the segments stay
        if self.cuts_unsaved {
            self.save_cuts(b);
            if self.cuts_unsaved {
                return Err(villa::Error::io(
                    "the history cannot write what it must not keep",
                ));
            }
        }
        let why = if secret {
            Some(Why::Secret)
        } else {
            (self.rule)(&path)
        };
        let packs = packs_in(b, &folder)?;
        let mut no = packs.last().map_or(1, |(no, _)| *no);
        // the last pack, and as many before it as a secret that was typed key by key can begin in
        let (mut first, mut count) = (packs.len(), 0);
        let mut read = Vec::new();
        while first > 0 && count < BACK {
            first -= 1;
            let entries = pack_entries(b, &packs[first].1)?;
            count += entries.len();
            read.push(entries);
        }
        let mut joined = Joined::default();
        let (mut old, mut lens) = (Vec::new(), Vec::new());
        for entries in read.into_iter().rev() {
            let had = old.len();
            joined.add(&mut old, entries);
            lens.push(old.len() - had);
        }
        let mut new = Vec::new();
        joined.add(&mut new, entries);
        // before anything is left out: what is new can complete a secret whose start is in the pack
        let dropped = matches!(why, Some(Why::Secret));
        let (masked_old, mut old, mut new) = masked(old, new, dropped);
        let mut pack = old.split_off(old.len() - lens.last().copied().unwrap_or(0));
        if masked_old {
            let mut left = old.as_slice();
            for ((no, _), len) in packs[first..].iter().zip(&lens) {
                if left.is_empty() {
                    break;
                }
                let (of_it, after) = left.split_at(*len);
                left = after;
                write_pack(b, &folder.join(format!("{no:06}{PACK}")), of_it)?;
            }
        }
        new = match why {
            // nothing of the time is kept, and the list says so
            Some(why) => new
                .last()
                .map(|e| Entry::Gap {
                    time_ms: e.time_ms(),
                    why,
                })
                .into_iter()
                .collect(),
            None => cut(&self.cuts, &path, new, !packs.is_empty()),
        };
        said_once(&pack, &mut new);
        // with nothing before it, a gap for what is not kept at all says nothing; a change that was too large does
        let adds = !(new.is_empty() || why.is_some() && packs.is_empty());
        if !adds && !masked_old {
            return Ok(());
        }
        eitri::fs::create_dir_all(b, &folder)?;
        eitri::fs::set_permissions(b, &folder, Permissions::from_mode(0o700))?;
        put_file(
            b,
            &folder.join(NAME),
            std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()),
        )?;
        let size: usize = pack.iter().chain(&new).map(size_of_entry).sum();
        if adds && size as u64 > self.limits.pack && !pack.is_empty() {
            if masked_old {
                write_pack(b, &folder.join(format!("{no:06}{PACK}")), &pack)?;
            }
            no += 1;
            pack = Vec::new();
        }
        if adds {
            pack.extend(new);
        }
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
            let gone = if aged {
                Gone::Days(self.limits.days)
            } else {
                Gone::Size
            };
            put_file(b, &folder.join(GONE), gone.word().as_bytes())?;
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
            put_file(b, &folder.join(GONE), Gone::Size.word().as_bytes())?;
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

    /// `of`: only the packs of these files.
    fn forget_text(
        &self,
        b: &saman::Blocking,
        text: &str,
        of: Option<&HashSet<PathBuf>>,
        out: &mut Forgot,
    ) {
        for (folder, path) in self.files(b) {
            let path = path.unwrap_or_else(|| folder.clone());
            if of.is_some_and(|of| !of.contains(&path)) {
                continue;
            }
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
        put_file(
            b,
            &new.join(NAME),
            std::os::unix::ffi::OsStrExt::as_bytes(to.as_os_str()),
        )
    }
}

/// The folders that [`Owner::renamed`] set aside of the history in `folder`.
fn older_of(b: &saman::Blocking, folder: &Path) -> Vec<PathBuf> {
    let all = folder.parent().and_then(|p| eitri::fs::read_dir(b, p).ok());
    all.into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.file_stem() == folder.file_name())
        .filter(|p| {
            let ext = p.extension().and_then(|e| e.to_str());
            ext.is_some_and(|e| e.starts_with("older-"))
        })
        .collect()
}

fn size_of_entry(e: &Entry) -> usize {
    let mut b = Vec::new();
    e.put(&mut b);
    b.len()
}

/// Masks `text` in the packs of one file. The packs are read as one, so a text that goes over two of them is found.
fn forget_in(b: &saman::Blocking, folder: &Path, text: &str) -> villa::Result<bool> {
    let packs = packs_in(b, folder)?;
    let mut all = Vec::new();
    let mut ends = Vec::with_capacity(packs.len());
    for (_, pack) in &packs {
        all.extend(pack_entries(b, pack)?);
        ends.push(all.len());
    }
    let changed = forget::mask(&mut all, text);
    let mut from = 0;
    for ((_, pack), end) in packs.iter().zip(ends) {
        if changed.range(from..end).next().is_some() {
            write_pack(b, pack, &all[from..end])?;
        }
        from = end;
    }
    Ok(!changed.is_empty())
}
