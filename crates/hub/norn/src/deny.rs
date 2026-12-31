//! The personal-notes deny-list (Task 9; storage §5.6, calls 8 and 19): everything under `HOME/org/` except
//! `HOME/org/board.org`, compared after `canonicalize`. A hard tier no opt-in lifts; a soft tier the user's per-file
//! opt-ins (`<config>/personal-notes-allow.json`) lift. The user adds files, folders and globs to the hard tier in
//! `<config>/personal-notes-deny.json` (question 5). Every door checks every path a record carries ([`paths_of`],
//! [`DenyList::check_record`]). `read` is the only constructor, and nothing sets a list's contents. The hub has one list, and
//! a door gets it only from a look at the files ([`SharedDeny::look`]).
//!
//! Pure Rust over `std::fs` (no `/proc`): the same on Linux, macOS and Android.

use std::borrow::Cow;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use sha1::{Digest, Sha1};
use tokio::sync::watch;

use crate::hidden;

mod crossing;
mod look;
mod private;
mod second;
mod sieve;
mod worktrees;

use look::Origin;
#[cfg(any(test, feature = "test-hooks"))]
pub use look::Step;
pub use look::{After, AskHub, HubAnswer, LOOK_WITHIN, Looked, Moved};
pub use private::{names, top_of, why_private};
pub use sieve::Sieve;

/// The owner of the list in force and of the stamps of the files that it was loaded from: the one of the hub, which every
/// door of the hub asks. It gives no list by itself. A door makes a look for each question ([`SharedDeny::look`], where the
/// rules of it are) and takes its list from the answer ([`Looked`]). A change of the list is an event
/// ([`SharedDeny::changes`]). The search asks for a list that says all that the user keeps out ([`Looked::search`]); the
/// work graph takes the list as it is ([`Looked::now`]).
///
/// The process of the search has one too ([`SharedDeny::of_hub`]). It reads none of the user's files: its list is what its
/// hub told last ([`crossing`]), it asks the hub for each look, and it has no list before the first word and after the end of
/// its link.
#[derive(Clone, Debug)]
pub struct SharedDeny(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    held: Mutex<Held>,
    /// The generation of what is held. It moves under the lock of `held`, so who reads a number and then what is held has
    /// that generation or a later one.
    generation: watch::Sender<u64>,
    /// Counts what [`SharedDeny::words`] tells. For another list it moves after the generation.
    words: watch::Sender<u64>,
    origin: Origin,
    turns: Mutex<look::Turns>,
    done: watch::Sender<look::Done>,
    /// The pool that the list was made on: the looks run there.
    home: Option<saman::Handle>,
}

/// What [`SharedDeny`] holds. In the hub it is always `Told`: there the user's files say it.
#[derive(Debug)]
enum Held {
    /// The hub has not said yet what the user keeps out.
    NotTold,
    Told(InForce),
    /// The link to the hub has ended, and with it the word of what the user keeps out: nothing leaves the process any more. The
    /// work that still runs holds to what was told last (none: nothing was).
    Over(Option<InForce>),
}

/// Why there is no list that says all that the user keeps out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoList {
    /// The user's file has a problem.
    Broken(Broken),
    /// The process of the search has none from its hub, or none any more.
    NotTold,
    /// The look at the user's files gave no answer, for this reason, so nobody knows whether the last list is still right.
    NoLook(String),
}

impl NoList {
    /// The mark of the problem that the user can bypass ([`Broken::mark`]); empty when there is none.
    pub fn mark(&self) -> &str {
        match self {
            NoList::Broken(broken) => broken.mark(),
            NoList::NotTold | NoList::NoLook(_) => "",
        }
    }
}

impl std::fmt::Display for NoList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoList::Broken(broken) => broken.fmt(f),
            NoList::NotTold => f.write_str("the hub has not said which files the user keeps out"),
            NoList::NoLook(why) => {
                write!(
                    f,
                    "it is not known now which files the user keeps out ({why})"
                )
            }
        }
    }
}

/// The user's list in the hub, or as the hub told it.
#[derive(Clone, Debug)]
struct InForce {
    now: Arc<DenyList>,
    /// The last list that was not [`Broken`], since the hub started.
    whole: Option<Arc<DenyList>>,
    /// The user lets the search go on past the problem of `now` ([`SharedDeny::bypass`]): the list that holds meanwhile. In
    /// memory only, so a restart of the hub ends it.
    bypass: Option<Arc<DenyList>>,
}

/// `personal-notes-deny.json` has a problem, or it went away, so nobody knows all that the user keeps out. WHY names no path
/// (an entry by its place in the file), so it may be shown to an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Broken {
    why: String,
    /// A hash of the file as read (of its stamp when its bytes cannot be read) and of WHY.
    mark: String,
    /// The file has a list of entries, and only some of them are bad.
    entries: bool,
}

impl Broken {
    fn new(why: String, as_read: &[u8], entries: bool) -> Broken {
        let mut hash = Sha1::new();
        hash.update(as_read);
        hash.update([0]);
        hash.update(why.as_bytes());
        let mark = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Broken { why, mark, entries }
    }

    /// Says which problem of which bytes this is, for [`SharedDeny::bypass`].
    pub fn mark(&self) -> &str {
        &self.mark
    }
}

/// What still holds of the user's list while the search goes on past a problem of its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holds {
    /// The entries of the file that are right.
    GoodEntries,
    /// The last list of this hub that had no problem.
    LastWhole,
    /// Nothing of the user's: the built-in entries.
    BuiltIns,
}

/// Whether the search has a list to hold to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DenyState {
    /// Only in the process of the search ([`NoList::NotTold`]).
    NotTold,
    InForce,
    /// The search is stopped; HOLDS is what a bypass would hold to.
    Stopped(Broken, Holds),
    Bypassed(Broken, Holds),
}

impl std::fmt::Display for Broken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{DENY_FILE}: {}", self.why)
    }
}

impl InForce {
    fn of(now: Arc<DenyList>) -> InForce {
        let whole = now.broken.is_none().then(|| now.clone());
        InForce {
            now,
            whole,
            bypass: None,
        }
    }

    /// This word after WAS: a list that says the same as one of WAS is that one, so nobody takes it for another list.
    fn after(mut self, was: &InForce) -> InForce {
        let keep = |list: &mut Arc<DenyList>, old: &Arc<DenyList>| {
            if list.same(old) && list.bypassed == old.bypassed {
                list.clone_from(old);
            }
        };
        keep(&mut self.now, &was.now);
        for (list, old) in [
            (&mut self.whole, &was.whole),
            (&mut self.bypass, &was.bypass),
        ] {
            if let (Some(list), Some(old)) = (list, old) {
                keep(list, old);
            }
        }
        self
    }

    fn search(&self) -> Result<Arc<DenyList>, Broken> {
        match (&self.now.broken, &self.bypass) {
            (None, _) => Ok(self.now.clone()),
            (Some(_), Some(list)) => Ok(list.clone()),
            (Some(broken), None) => Err(broken.clone()),
        }
    }

    /// [`Looked::door`].
    fn door(&self) -> Arc<DenyList> {
        self.search().unwrap_or_else(|broken| {
            Arc::new(DenyList {
                closed: true,
                ..self.now.with(broken)
            })
        })
    }

    /// The problem of a list whose file is not there, when a file was there: an editor may be writing it again, and nobody
    /// knows what it keeps out then. None when there was no file, or an empty list. A file that stays away has one problem.
    fn gone(&self) -> Option<Broken> {
        if self.now.missing && self.now.broken.is_some() {
            return self.now.broken.clone();
        }
        let had = match (&self.now.broken, self.now.user.len()) {
            (None, 0) => return None,
            (Some(_), _) => "had a problem before".to_string(),
            (None, 1) => "had 1 entry".to_string(),
            (None, n) => format!("had {n} entries"),
        };
        let why = format!(
            "the file is gone, and it {had} (to keep nothing out, write an empty list, {{\"version\": 1, \"entries\": []}}, \
             or start the hub again)"
        );
        // another list that goes is another problem
        let was = format!("{:?}{:?}", self.now.user, self.now.broken);
        Some(Broken::new(why, was.as_bytes(), false))
    }

    /// What a bypass of BROKEN, the problem of `now`, holds to.
    fn holds(&self, broken: &Broken) -> Holds {
        match (broken.entries, &self.whole) {
            (true, _) => Holds::GoodEntries,
            (false, Some(_)) => Holds::LastWhole,
            (false, None) => Holds::BuiltIns,
        }
    }

    /// The bypass of the problem of `now`; false when it has none.
    fn go_past(&mut self) -> bool {
        let Some(broken) = &self.now.broken else {
            return false;
        };
        let holds = self.holds(broken);
        let of = match (holds, &self.whole) {
            (Holds::LastWhole, Some(whole)) => whole,
            _ => &self.now,
        };
        self.bypass = Some(Arc::new(of.past(broken, holds)));
        true
    }

    fn state(&self) -> DenyState {
        match (&self.now.broken, &self.bypass) {
            (None, _) => DenyState::InForce,
            (Some(broken), None) => DenyState::Stopped(broken.clone(), self.holds(broken)),
            (Some(broken), Some(list)) => DenyState::Bypassed(
                broken.clone(),
                list.bypassed.unwrap_or_else(|| self.holds(broken)),
            ),
        }
    }
}

impl SharedDeny {
    fn holding(held: Held, origin: Origin) -> SharedDeny {
        let (turns, done) = look::turns();
        SharedDeny(Arc::new(Shared {
            held: Mutex::new(held),
            generation: watch::Sender::new(0),
            words: watch::Sender::new(0),
            origin,
            turns,
            done,
            // none where no pool is: a look runs on its first question's then
            home: saman::Handle::current().ok(),
        }))
    }

    /// What the last look found, for a status. It gives no list and no answer about a file.
    pub fn state(&self) -> DenyState {
        match &*saman::lock(&self.0.held) {
            Held::Told(held) => held.state(),
            Held::NotTold | Held::Over(_) => DenyState::NotTold,
        }
    }

    /// F on what the hub holds; true when it changed it, and then every follower hears of it.
    fn change(&self, f: impl FnOnce(&mut InForce) -> bool) {
        let mut held = saman::lock(&self.0.held);
        if let Held::Told(in_force) = &mut *held
            && f(in_force)
        {
            self.0.generation.send_modify(|n| *n += 1);
            self.0.words.send_modify(|n| *n += 1);
        }
    }

    /// The search goes on past the problem that has MARK, until the file is another one, [`SharedDeny::end_bypass`], or a
    /// restart of the hub. Only for the user's own word. False, and nothing changes, when the file has another problem now or
    /// none: the user has not seen that one.
    pub fn bypass(&self, mark: &str) -> bool {
        let mut done = false;
        self.change(|held| {
            let seen = held.now.broken.as_ref().is_some_and(|b| b.mark == mark);
            done = seen;
            seen && held.bypass.is_none() && held.go_past()
        });
        done
    }

    /// The search is stopped again, when the user bypassed a problem.
    pub fn end_bypass(&self) {
        self.change(|held| held.bypass.take().is_some());
    }

    /// LIST, which a look loaded, is in force from now on, and every follower hears of it; a list that says the same as the
    /// one in force changes nothing. A list whose file went away since the last one is [`Broken`] ([`InForce::gone`]).
    fn put(&self, mut list: Arc<DenyList>) {
        self.change(|held| {
            if list.missing
                && let Some(broken) = held.gone()
            {
                list = Arc::new(list.with(broken));
            }
            let other = !held.now.same(&list);
            if other {
                if list.broken.is_none() {
                    held.whole = Some(list.clone());
                }
                let mark = |l: &DenyList| l.broken.as_ref().map(|b| b.mark.clone());
                // the same bytes with the same problem (another file beside it moved): the user has seen it
                let seen = held.bypass.take().is_some() && mark(&held.now) == mark(&list);
                held.now = list;
                if seen {
                    held.go_past();
                }
            }
            other
        });
    }

    /// Changes each time another list comes in force: the generation of what is held.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.0.generation.subscribe()
    }

    /// Changes each time another list comes in force, and when a look has an answer again after a door was refused for the
    /// want of one. For whoever does its work again then: the list can be the same one, which [`SharedDeny::changes`] says.
    pub fn words(&self) -> watch::Receiver<u64> {
        self.0.words.subscribe()
    }

    /// What the hub holds now, as the value that [`SharedDeny::told`] takes in the process of the search. It has the user's
    /// paths in it: only for the link.
    pub fn crossing(&self) -> Value {
        let held = saman::lock(&self.0.held);
        match &*held {
            Held::Told(in_force) => crossing::value(*self.0.generation.borrow(), in_force),
            // a process tells nobody a list
            Held::NotTold | Held::Over(_) => Value::Null,
        }
    }

    /// The hub's word VALUE is in force from now on, with its generation. An error, and nothing changes, when VALUE is not
    /// whole: a part of a list would open what the rest keeps out. After [`SharedDeny::over`] no word counts.
    ///
    /// The hub tells a list on its own and as the answer of a look, so one word can overtake another: an older list never
    /// takes the place of a newer one, and the same one told again changes nothing. It can say that the hub has an answer
    /// again, and then whoever was refused here hears of it ([`SharedDeny::words`]).
    pub fn told(&self, value: Value) -> villa::Result<()> {
        let (generation, in_force) = crossing::read(value)?;
        {
            let mut held = saman::lock(&self.0.held);
            let has = *self.0.generation.borrow();
            let next = match &*held {
                Held::NotTold => Some(in_force),
                Held::Told(now) => {
                    let old = generation < has || generation == has && now.now.same(&in_force.now);
                    (!old).then(|| in_force.after(now))
                }
                Held::Over(_) => None,
            };
            if let Some(next) = next {
                *held = Held::Told(next);
                self.0.generation.send_replace(generation);
                self.0.words.send_modify(|n| *n += 1);
            }
        }
        self.answers_again();
        Ok(())
    }

    /// The link to the hub has ended: no list is in force any more, and none comes.
    pub fn over(&self) {
        let mut held = saman::lock(&self.0.held);
        *held = match std::mem::replace(&mut *held, Held::NotTold) {
            Held::NotTold => Held::Over(None),
            Held::Told(last) => Held::Over(Some(last)),
            over @ Held::Over(_) => over,
        };
        self.0.generation.send_modify(|n| *n += 1);
        self.0.words.send_modify(|n| *n += 1);
    }
}

/// Call 19's hard tier besides `HOME/org/notes.org`: under `HOME/org/` at any depth, a file whose name (case folded)
/// starts with one of these, or a file under a directory so named. Data: an answer to question 5 changes only this.
pub const HARD_PATTERNS: &[&str] = &["notes", "journal", "diary", "personal"];

/// The user's per-file opt-ins (call 8): `{"version": 1, "paths": [...]}`, mode 0600.
pub const ALLOW_FILE: &str = "personal-notes-allow.json";

/// The user's own hard entries (question 5): `{"version": 1, "entries": [{"kind": "file"|"folder"|"glob", "path":
/// "…"}]}`, mode 0600.
pub const DENY_FILE: &str = "personal-notes-deny.json";

/// What an answer says when another list came in force while it was made: it does not leave.
pub const LIST_MOVED: &str = "the deny list changed while this answer was made: ask again";

/// Either file larger than this is refused unread.
const MAX_FILE: u64 = 1 << 20;

/// The bad entries that [`Broken`] names one by one; it counts the rest.
const BAD_NAMED: usize = 3;

/// Links followed while resolving one path (Linux's own limit).
const MAX_LINKS: u32 = 40;

/// Which tier denied a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// Never lifted.
    Hard,
    /// Lifted per file by an opt-in.
    Soft,
}

/// A path's verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// Exactly `HOME/org/board.org`.
    Board,
    /// A soft-tier file the user opted in.
    OptedIn,
    /// WHY never names the path, so it may be shown to an agent.
    Denied {
        why: String,
        tier: Tier,
    },
}

/// What a reader of a record file does with it ([`DenyList::file`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDoor {
    Open,
    /// The user keeps the file out: it counts as a file that is not there.
    Denied,
    /// No decision of the user keeps it out, but a fault of the user's files, or it is an opted-in file that is not there
    /// now ([`DenyList::keeps`]): it is not read, and its records stay.
    Waits,
}

/// A project root's verdict (door 3, the indexers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootVerdict {
    Allowed,
    /// The root lies inside the denied root.
    Denied {
        why: String,
    },
    /// The root contains denied paths (e.g. `HOME` itself): the indexer skips them. A glob entry lists the names it
    /// matches now; an indexer that follows links still checks each file with [`DenyList::check`].
    Contains {
        denied: Vec<PathBuf>,
    },
}

/// Where a record came from: put-parsed's typed source, or schema 6's source strings (`"spec /path"`, a path,
/// `"commit"`, `"branch"`, `"recorded"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    File(PathBuf),
    Spec(PathBuf),
    Commit,
    Branch,
    Recorded,
}

impl Source {
    /// Schema 6's source string; `None` for a form that is none of the known ones (a door denies it: "unknown source
    /// form", never a relative path).
    pub fn parse(s: &str) -> Option<Source> {
        match s {
            "commit" => Some(Source::Commit),
            "branch" => Some(Source::Branch),
            "recorded" => Some(Source::Recorded),
            _ => match s.strip_prefix("spec ") {
                Some(rest) if Path::new(rest).is_absolute() => {
                    Some(Source::Spec(PathBuf::from(rest)))
                }
                Some(_) => None,
                None if Path::new(s).is_absolute() => Some(Source::File(PathBuf::from(s))),
                None => None,
            },
        }
    }
}

/// The kind of a user-added hard entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Folder,
    /// `*` and `?` in the last part only; it also denies everything under a folder it matches.
    Glob,
}

/// A user-added hard entry as loaded: PATH resolved (for a glob, its folder resolved and the pattern as the last
/// part). A file or folder entry denies PATH and everything under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserEntry {
    pub kind: EntryKind,
    pub path: PathBuf,
}

impl UserEntry {
    /// The folder or file outside which the entry denies nothing: a glob's folder, else its path.
    fn zone(&self) -> &Path {
        match self.kind {
            EntryKind::File | EntryKind::Folder => &self.path,
            EntryKind::Glob => self.path.parent().unwrap_or(&self.path),
        }
    }
}

/// Whether one of A and B holds the other (or they are the same).
fn overlap(a: &Path, b: &Path) -> bool {
    let (a, b) = (fold(a), fold(b));
    a.starts_with(&*b) || b.starts_with(&*a)
}

/// The deny-list as loaded; no setter.
#[derive(Debug)]
pub struct DenyList {
    /// The HOME that the list is for; empty while the list is not known.
    home: PathBuf,
    org: PathBuf,
    board: PathBuf,
    notes: PathBuf,
    opt_ins: Vec<PathBuf>,
    /// The opt-ins whose file is not there: they open nothing, but the user did not take them out ([`DenyList::keeps`]).
    absent: Vec<PathBuf>,
    user: Vec<UserEntry>,
    /// The other agent CLIs' session folders ([`cli_session_dirs`]): hard tier, never indexed or carried.
    sessions: Vec<PathBuf>,
    warnings: Vec<String>,
    /// There is no deny file.
    missing: bool,
    /// The deny file's problem: the entries of the user that this list has are not all of them.
    broken: Option<Broken>,
    /// A fault of one of the two files that dropped every opt-in and is not `broken`. It names no path.
    fault: Option<String>,
    /// The user lets the search go on past `broken`, with this much of the list ([`SharedDeny::bypass`]).
    bypassed: Option<Holds>,
    /// Every path is denied: the list of a door while `broken` stands ([`Looked::door`]).
    closed: bool,
}

/// What a read of the two files gave.
struct Loaded {
    list: DenyList,
    /// The disk did not give one of the files, so the same files can say something else at the next read.
    unread: bool,
}

/// [`DenyList::report`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// How many files the user opted in.
    pub opted_in: usize,
    pub warnings: Vec<String>,
    /// [`DenyList::waits`].
    pub waits: Option<String>,
}

/// The folders where Claude Code, Codex and Gemini CLI keep every past session, the user's own words: Claude's
/// `projects/` (under `$CLAUDE_CONFIG_DIR`, else `HOME/.claude`), Codex's `sessions/` and `archived_sessions/` (under
/// `$CODEX_HOME`, else `HOME/.codex`) and Gemini's `tmp/` (under `$GEMINI_CLI_HOME/.gemini`, else `HOME/.gemini`).
/// Only the user reads them, through the hub's past sessions; no indexer and no record reaches them.
pub fn cli_session_dirs(
    b: &saman::Blocking,
    home: &Path,
    var: impl Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let dir = |v: &str| var(v).filter(|s| !s.is_empty()).map(PathBuf::from);
    let claude = dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude"));
    let codex = dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
    let gemini = dir("GEMINI_CLI_HOME")
        .map(|h| h.join(".gemini"))
        .unwrap_or_else(|| home.join(".gemini"));
    [
        claude.join("projects"),
        codex.join("sessions"),
        codex.join("archived_sessions"),
        gemini.join("tmp"),
    ]
    .into_iter()
    .map(|p| resolve(b, &p).unwrap_or(p))
    .collect()
}

impl DenyList {
    /// The list for HOME, with the user's hard entries from `CONFIG_DIR/personal-notes-deny.json` and the opt-ins of
    /// `CONFIG_DIR/personal-notes-allow.json`.
    /// - Missing files mean none; a deny file that went away while the hub runs is a problem for the search
    ///   ([`SharedDeny::put`]).
    /// - The opt-in file: unreadable, malformed or group/other-writable means none, with a warning; an entry that is
    ///   not an existing regular file under the denied root is ignored, with a warning; an entry in the hard tier is
    ///   kept (it opens nothing) with a warning.
    /// - The deny file: unreadable or malformed means the built-ins only; group/other-writable still applies its
    ///   entries; a bad entry is ignored. Each of these warns and also drops every opt-in (fail closed: what the user
    ///   meant to keep out is not known). A file or an entry that cannot be read makes the list [`Broken`] too, which
    ///   stops the search ([`Looked::search`]).
    fn read(b: &saman::Blocking, home: &Path, config_dir: &Path) -> Loaded {
        let mut unread = false;
        let literal = home.join("org");
        let org = resolve(b, &literal).unwrap_or(literal);
        let mut list = DenyList {
            home: home.to_owned(),
            board: org.join("board.org"),
            notes: org.join("notes.org"),
            org,
            opt_ins: Vec::new(),
            absent: Vec::new(),
            user: Vec::new(),
            sessions: cli_session_dirs(b, home, stig::var),
            warnings: Vec::new(),
            missing: false,
            broken: None,
            fault: None,
            bypassed: None,
            closed: false,
        };
        if list.load_user_entries(b, home, config_dir, &mut unread) {
            if eitri::fs::present(b, config_dir.join(ALLOW_FILE)) {
                list.warnings.push(format!(
                    "{ALLOW_FILE}: not applied while {DENY_FILE} has problems; no file is opened"
                ));
            }
        } else {
            list.load_opt_ins(b, home, config_dir, &mut unread);
        }
        Loaded { list, unread }
    }

    /// A list of its own, for a test. The product has one list, and a door gets it from [`SharedDeny::look`].
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn load(b: &saman::Blocking, home: &Path, config_dir: &Path) -> DenyList {
        DenyList::read(b, home, config_dir).list
    }

    /// What `drgnx doctor` says of the two files as they are now, in its own process: it reads no file of the user under the
    /// list, so it gets none.
    pub fn report(b: &saman::Blocking, home: &Path, config_dir: &Path) -> Report {
        let list = DenyList::read(b, home, config_dir).list;
        Report {
            opted_in: list.opt_ins.len(),
            waits: list.waits(),
            warnings: list.warnings,
        }
    }

    /// Why this list deletes no record ([`crate::privacy::apply`]), in words for the user that name no path; none when the
    /// two files are right, so what they keep out is what the user decided. An entry of the opt-in file that opens nothing
    /// is no fault of the file.
    pub fn waits(&self) -> Option<String> {
        let broken = self.broken.as_ref().map(ToString::to_string);
        broken.or_else(|| self.fault.clone()).map(|why| {
            format!("{why}: nothing is removed from the work graph until the file is right")
        })
    }

    /// Why this list denies every path, in words for the user that name no path: only the list of [`Looked::door`]
    /// while the user's file has a problem.
    pub fn closed(&self) -> Option<String> {
        let broken = self.broken.as_ref().filter(|_| self.closed)?;
        Some(format!(
            "{broken}: no file of yours goes in or out of the work graph until the file is right"
        ))
    }

    /// Whether the record file at PATH is read: the one question of each reader.
    pub fn file(&self, b: &saman::Blocking, path: &Path) -> FileDoor {
        match self.check(b, path) {
            Verdict::Denied { .. } if self.waits().is_some() || self.keeps(b, path) => {
                FileDoor::Waits
            }
            Verdict::Denied { .. } => FileDoor::Denied,
            Verdict::Allowed | Verdict::Board | Verdict::OptedIn => FileDoor::Open,
        }
    }

    /// Whether the records of PATH, which is denied, stay all the same: the user opted the file in, and it is not there now.
    pub fn keeps(&self, b: &saman::Blocking, path: &Path) -> bool {
        // an opt-in opens the soft tier only
        let Verdict::Denied {
            tier: Tier::Soft, ..
        } = self.check(b, path)
        else {
            return false;
        };
        let Some(real) = resolve(b, path) else {
            return false;
        };
        self.absent.iter().any(|a| fold(a) == fold(&real))
    }

    /// The opt-ins whose file is not there, resolved.
    pub(crate) fn names_files(&self) -> bool {
        self.closed || self.broken.is_some() || self.fault.is_some() || !self.user.is_empty()
    }

    pub fn absent(&self) -> &[PathBuf] {
        &self.absent
    }

    /// The HOME that `~` means in a path that this list judges; none while the list is not known.
    pub(crate) fn home(&self) -> Option<&Path> {
        (!self.home.as_os_str().is_empty()).then_some(&*self.home)
    }

    /// PATH's verdict, resolved first (`..`, `//`, links); the hard tier before the opt-ins. PATH is denied when its
    /// resolved form is, and also when the name it was given by is (a link in `~/org` to a file elsewhere). A hidden file
    /// of a mirror ([`crate::hidden`]) has the text of its file, so it is denied when its file is. A relative path is
    /// denied.
    pub fn check(&self, b: &saman::Blocking, path: &Path) -> Verdict {
        self.check_with(b, path, &second::Second::default())
    }

    /// [`DenyList::check`] with the listed files under a second name that SECOND keeps for a question.
    fn check_with(&self, b: &saman::Blocking, path: &Path, second: &second::Second) -> Verdict {
        if !path.is_absolute() {
            return denied("not an absolute path", Tier::Hard);
        }
        if let Some(why) = self.closed() {
            return denied(&why, Tier::Hard);
        }
        let Some(real) = resolve(b, path) else {
            return denied("the path cannot be resolved", Tier::Hard);
        };
        let named = lexical(path);
        let mut worst = self.verdict(&real);
        let mut others = vec![self.verdict(&named)];
        for at in [&real, &named] {
            others.extend(hidden::file_of(at).map(|file| self.check_with(b, &file, second)));
        }
        for v in others {
            if strictness(&v) > strictness(&worst) {
                worst = v;
            }
        }
        // an entry covers its path in every checkout of its repository
        if strictness(&worst) < 2
            && let Some(why) = worktrees::covers(b, &self.user, |p| self.user_hit(&fold(p)), &real)
        {
            worst = denied(why, Tier::Hard);
        }
        if strictness(&worst) < 2
            && let Some(why) = second.why(b, &self.user, &real)
        {
            worst = denied(&why, Tier::Hard);
        }
        worst
    }

    /// A record's verdict: denied when any path it carries ([`paths_of`]) is, the hard tier first; otherwise
    /// `Allowed`. A door that has only a source string denies the record when [`Source::parse`] answers `None`.
    pub fn check_record(
        &self,
        b: &saman::Blocking,
        source: &Source,
        id: &str,
        data: &Value,
    ) -> Verdict {
        let mut worst = Verdict::Allowed;
        for path in paths_of(source, id, data) {
            match self.check(b, &path) {
                v @ Verdict::Denied {
                    tier: Tier::Hard, ..
                } => return v,
                v @ Verdict::Denied { .. } if worst == Verdict::Allowed => worst = v,
                _ => {}
            }
        }
        worst
    }

    /// A project root's verdict: a root inside the denied root (or a user entry) is refused, even an opted-in file.
    pub fn check_root(&self, b: &saman::Blocking, root: &Path) -> RootVerdict {
        match self.check(b, root) {
            Verdict::Denied { why, .. } => return RootVerdict::Denied { why },
            Verdict::Board | Verdict::OptedIn => {
                return RootVerdict::Denied {
                    why: "personal notes (under ~/org)".into(),
                };
            }
            Verdict::Allowed => {}
        }
        let real = resolve(b, root).unwrap_or_else(|| root.to_path_buf());
        let inside = |p: &Path| fold(p).starts_with(&*fold(&real));
        let mut denied = Vec::new();
        if inside(&self.org) {
            denied.push(self.org.clone());
        }
        for s in &self.sessions {
            if inside(s) && eitri::fs::present(b, s) {
                denied.push(s.clone());
            }
        }
        for entry in &self.user {
            match entry.kind {
                EntryKind::File | EntryKind::Folder => {
                    if inside(&entry.path) {
                        denied.push(entry.path.clone());
                    }
                }
                EntryKind::Glob => {
                    if let (Some(dir), Some(pattern)) =
                        (entry.path.parent(), entry.path.file_name())
                        && inside(dir)
                    {
                        denied.extend(glob_matches(b, dir, &pattern.to_string_lossy()));
                    }
                }
            }
        }
        // the same entries in the other checkouts of their repositories that lie in the root
        for entry in &self.user {
            for dir in worktrees::forms(b, entry) {
                if !inside(&dir) {
                    continue;
                }
                match (entry.kind, entry.path.file_name()) {
                    (EntryKind::Glob, Some(pattern)) => {
                        denied.extend(glob_matches(b, &dir, &pattern.to_string_lossy()));
                    }
                    _ if eitri::fs::present(b, &dir) => denied.push(dir),
                    _ => {}
                }
            }
        }
        denied.sort();
        denied.dedup();
        if denied.is_empty() {
            RootVerdict::Allowed
        } else {
            RootVerdict::Contains { denied }
        }
    }

    /// Whether OTHER gives every path the verdict that this list gives, and has the same warnings.
    fn same(&self, other: &DenyList) -> bool {
        self.org == other.org
            && self.opt_ins == other.opt_ins
            && self.absent == other.absent
            && self.user == other.user
            && self.sessions == other.sessions
            && self.warnings == other.warnings
            && self.broken == other.broken
    }

    /// The problem that the user lets the search go on past, and what of the list holds: some only for the list of a bypass.
    pub fn bypassed(&self) -> Option<(&Broken, Holds)> {
        self.broken.as_ref().zip(self.bypassed)
    }

    /// The list while there is none, for the reason WHY: every path is denied, and no record goes.
    fn unknown(why: &NoList) -> DenyList {
        let why = why.to_string();
        DenyList {
            home: PathBuf::new(),
            org: PathBuf::new(),
            board: PathBuf::new(),
            notes: PathBuf::new(),
            opt_ins: Vec::new(),
            absent: Vec::new(),
            user: Vec::new(),
            sessions: Vec::new(),
            warnings: Vec::new(),
            missing: false,
            broken: Some(Broken::new(why, &[], false)),
            fault: None,
            bypassed: None,
            closed: true,
        }
    }

    /// This list with the problem BROKEN.
    fn with(&self, broken: Broken) -> DenyList {
        DenyList {
            home: self.home.clone(),
            org: self.org.clone(),
            board: self.board.clone(),
            notes: self.notes.clone(),
            opt_ins: self.opt_ins.clone(),
            absent: self.absent.clone(),
            user: self.user.clone(),
            sessions: self.sessions.clone(),
            warnings: self.warnings.clone(),
            missing: self.missing,
            broken: Some(broken),
            fault: self.fault.clone(),
            bypassed: None,
            closed: false,
        }
    }

    /// This list for a search that goes on past BROKEN, with HOLDS of the user's entries. The opt-ins stay dropped.
    fn past(&self, broken: &Broken, holds: Holds) -> DenyList {
        DenyList {
            opt_ins: Vec::new(),
            bypassed: Some(holds),
            ..self.with(broken.clone())
        }
    }

    /// What this list keeps out below ROOT, canonical, as patterns relative to it (`**/` any folders, a last `**` all
    /// below, `*` and `?` within one name), for a sandbox that judges paths by patterns. An entry that holds ROOT gives
    /// `**`; an opt-in takes nothing out.
    pub fn patterns(&self, root: &Path) -> Vec<String> {
        let folder = |at: &Path, last: Option<&str>| -> Vec<String> {
            if root.starts_with(at) && last.is_none() {
                return vec!["**".to_owned()];
            }
            let Ok(below) = at.strip_prefix(root) else {
                return Vec::new();
            };
            let below = below.join(last.unwrap_or_default());
            let below = below.to_string_lossy();
            let below = below.trim_end_matches('/');
            vec![below.to_owned(), format!("{below}/**")]
        };
        let mut all: Vec<String> = Vec::new();
        for entry in &self.user {
            all.extend(match entry.kind {
                EntryKind::File | EntryKind::Folder => folder(&entry.path, None),
                EntryKind::Glob => {
                    let name = entry.path.file_name().and_then(|n| n.to_str());
                    folder(entry.zone(), name)
                }
            });
        }
        for at in self.sessions.iter().chain(std::iter::once(&self.org)) {
            if !at.as_os_str().is_empty() {
                all.extend(folder(at, None));
            }
        }
        all.sort();
        all.dedup();
        all
    }

    /// Why PATH is denied; none when it is not (allowed, the board, or opted in).
    pub fn refusal(&self, b: &saman::Blocking, path: &Path) -> Option<String> {
        match self.check(b, path) {
            Verdict::Denied { why, .. } => Some(why),
            Verdict::Allowed | Verdict::Board | Verdict::OptedIn => None,
        }
    }

    /// Whether this list may deny a path under ROOT, canonical: false only when none can be. Links are not followed: for a
    /// reader that never reads through one. An entry for a file reaches the hidden files of its mirror ([`crate::hidden`]).
    pub fn reaches(&self, b: &saman::Blocking, root: &Path) -> bool {
        self.may_hold(root) || self.crosses(b, root)
    }

    /// [`DenyList::reaches`] of one path by its names alone, with no look at the disk. A reader of many paths of one root
    /// asks [`DenyList::crosses`] of the root once, and this of each path.
    pub fn may_hold(&self, path: &Path) -> bool {
        overlap(&self.org, path)
            || self.sessions.iter().any(|s| overlap(s, path))
            || self.user.iter().any(|e| overlap(e.zone(), path))
            || worktrees::named(&self.user, path)
            || hidden::file_of(path).is_some_and(|file| self.may_hold(&file))
    }

    /// Whether ROOT or an entry is in a linked worktree, so an entry can hold under ROOT from another checkout with
    /// no name of a path that says so.
    pub fn crosses(&self, b: &saman::Blocking, root: &Path) -> bool {
        worktrees::crosses(b, root, &self.user.iter().collect::<Vec<_>>())
    }

    /// Whether OLD and this list may differ about being [`Verdict::Allowed`] for a path under ROOT, canonical. The opt-ins
    /// do not count: a file that needs one is not `Allowed` with it either. A bypass that began or ended counts everywhere:
    /// it holds more than files (no new vectors).
    pub fn moved_under(&self, b: &saman::Blocking, old: &DenyList, root: &Path) -> bool {
        let only_in = |a: &DenyList, other: &DenyList| {
            let changed: Vec<&UserEntry> =
                a.user.iter().filter(|e| !other.user.contains(e)).collect();
            changed.iter().any(|e| overlap(e.zone(), root)) || worktrees::crosses(b, root, &changed)
        };
        only_in(self, old)
            || only_in(old, self)
            || (self.org != old.org && (overlap(&self.org, root) || overlap(&old.org, root)))
            || self.sessions != old.sessions
            || self.bypassed.is_some() != old.bypassed.is_some()
    }

    /// The opt-ins kept, canonical (a kept hard-tier entry opens nothing; its warning says so).
    pub fn opt_ins(&self) -> &[PathBuf] {
        &self.opt_ins
    }

    /// The user's hard entries kept.
    pub fn user_entries(&self) -> &[UserEntry] {
        &self.user
    }

    /// What the doctor shows (ignored entries, an unsafe file).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The verdict of an absolute path already resolved or normalised.
    fn verdict(&self, path: &Path) -> Verdict {
        let p = fold(path);
        if self.user_hit(&p) {
            return denied("personal notes (your deny list)", Tier::Hard);
        }
        if self.sessions.iter().any(|s| p.starts_with(&*fold(s))) {
            return denied("another agent CLI's past sessions", Tier::Hard);
        }
        let Ok(rel) = p.strip_prefix(&*fold(&self.org)) else {
            return Verdict::Allowed;
        };
        if *p == *fold(&self.board) {
            return Verdict::Board;
        }
        if *p == *fold(&self.notes) || rel.components().any(hard_name) {
            return denied("personal notes (always kept out)", Tier::Hard);
        }
        if self.opt_ins.iter().any(|o| *fold(o) == *p) {
            return Verdict::OptedIn;
        }
        denied("personal notes (under ~/org)", Tier::Soft)
    }

    /// Whether a user entry at or below FOLDER, resolved, names a file that ends with the relative path REL, or a folder
    /// that holds such a file: a file of an org-wide record can lie in a nested repository or a worktree below the records'
    /// folder, and no walk of the disk finds them all. An entry elsewhere means no file of that folder.
    pub(crate) fn names_ending(&self, folder: &Path, rel: &Path) -> bool {
        let (folder, rel) = (fold(folder), fold(rel));
        let parts: Vec<Component<'_>> = rel.components().collect();
        if !parts.iter().all(|c| matches!(c, Component::Normal(_))) {
            return false;
        }
        self.user.iter().any(|entry| {
            let e = fold(&entry.path);
            let Ok(below) = e.strip_prefix(&*folder) else {
                return false;
            };
            (1..=parts.len()).any(|k| {
                let head: PathBuf = parts[..k - 1].iter().collect();
                let last = parts[k - 1].as_os_str();
                match entry.kind {
                    EntryKind::File | EntryKind::Folder => below.ends_with(head.join(last)),
                    EntryKind::Glob => {
                        let (Some(dir), Some(pattern)) = (below.parent(), below.file_name()) else {
                            return false;
                        };
                        let pattern = pattern.to_string_lossy();
                        // a pattern of `*` and `?` alone matches the first part of every path
                        (k > 1 || pattern.chars().any(|c| !matches!(c, '*' | '?')))
                            && wildcard(&pattern, &last.to_string_lossy())
                            && dir.ends_with(&head)
                    }
                }
            })
        })
    }

    /// Whether a user entry at or below FOLDER, resolved, can hold a file below the relative folder PREFIX: one that ends
    /// with a leading part of PREFIX, as [`DenyList::names_ending`] has it, or one that has all of PREFIX in it.
    pub(crate) fn names_within(&self, folder: &Path, prefix: &Path) -> bool {
        if self.names_ending(folder, prefix) {
            return true;
        }
        let (folder, prefix) = (fold(folder), fold(prefix));
        let parts: Vec<Component<'_>> = prefix.components().collect();
        !parts.is_empty()
            && self.user.iter().any(|entry| {
                let e = fold(entry.zone());
                let Ok(below) = e.strip_prefix(&*folder) else {
                    return false;
                };
                let named: Vec<Component<'_>> = below.components().collect();
                named.windows(parts.len()).any(|w| w == parts)
            })
    }

    /// Whether the list names something at or below FOLDER, resolved: a pattern of files below it may mean that.
    pub(crate) fn names_below(&self, folder: &Path) -> bool {
        let folder = fold(folder);
        let below = |p: &Path| fold(p).starts_with(&*folder);
        self.user.iter().any(|e| below(e.zone()))
            || self.sessions.iter().any(|s| below(s))
            || (!self.org.as_os_str().is_empty() && below(&self.org))
    }

    /// Whether a user entry covers P (folded).
    fn user_hit(&self, p: &Path) -> bool {
        self.user.iter().any(|entry| {
            let e = fold(&entry.path);
            match entry.kind {
                EntryKind::File | EntryKind::Folder => p.starts_with(&*e),
                EntryKind::Glob => {
                    if let (Some(dir), Some(pattern)) = (e.parent(), e.file_name())
                        && let Ok(rel) = p.strip_prefix(dir)
                        && let Some(Component::Normal(first)) = rel.components().next()
                    {
                        wildcard(&pattern.to_string_lossy(), &first.to_string_lossy())
                    } else {
                        false
                    }
                }
            }
        })
    }

    /// Reads DENY_FILE; true when it has a problem (opt-ins are then dropped). UNREAD is set when the disk did not give it.
    fn load_user_entries(
        &mut self,
        b: &saman::Blocking,
        home: &Path,
        config_dir: &Path,
        unread: &mut bool,
    ) -> bool {
        let (json, as_read, loose) = match read_json(b, &config_dir.join(DENY_FILE)) {
            Config::Missing => {
                self.missing = true;
                return false;
            }
            Config::Bad {
                why,
                as_read,
                unread: not_read,
            } => {
                *unread |= not_read;
                self.warnings.push(format!(
                    "{DENY_FILE}: {why}; only the built-in list applies"
                ));
                self.broken = Some(Broken::new(why, &as_read, false));
                return true;
            }
            Config::Read {
                json,
                as_read,
                loose,
            } => (json, as_read, loose),
        };
        let mut trouble = false;
        if loose {
            self.warnings.push(format!(
                "{DENY_FILE} is writable by group or others; its entries still apply"
            ));
            self.fault = Some(format!("{DENY_FILE} is writable by group or others"));
            trouble = true;
        }
        let entries = match versioned(&json, "entries") {
            Some(entries) => entries,
            None => {
                let why = "not {\"version\": 1, \"entries\": [...]}".to_string();
                self.warnings.push(format!(
                    "{DENY_FILE}: {why}; only the built-in list applies"
                ));
                self.broken = Some(Broken::new(why, &as_read, false));
                return true;
            }
        };
        let mut bad = Vec::new();
        for (at, value) in entries.iter().enumerate() {
            match user_entry(b, home, value) {
                Ok((entry, warning)) => {
                    if let Some(warning) = warning {
                        self.warnings.push(format!("{DENY_FILE}: {warning}"));
                        self.fault.get_or_insert(format!(
                            "{DENY_FILE}: entry {}: its path is not of its kind, or cannot be resolved",
                            at + 1
                        ));
                        trouble = true;
                    }
                    if !self.user.contains(&entry) {
                        self.user.push(entry);
                    }
                }
                Err((what, why)) => {
                    self.warnings
                        .push(format!("{DENY_FILE}: {what}: {why}: ignored"));
                    bad.push(format!("entry {}: {why}", at + 1));
                    trouble = true;
                }
            }
        }
        if !bad.is_empty() {
            let more = bad.len().saturating_sub(BAD_NAMED);
            bad.truncate(BAD_NAMED);
            if more > 0 {
                bad.push(format!("and {more} more"));
            }
            self.broken = Some(Broken::new(bad.join("; "), &as_read, true));
        }
        trouble
    }

    /// Reads ALLOW_FILE (after the user entries, so a hard-tier opt-in is seen as one). UNREAD is set when the disk did not
    /// give it.
    fn load_opt_ins(
        &mut self,
        b: &saman::Blocking,
        home: &Path,
        config_dir: &Path,
        unread: &mut bool,
    ) {
        let read = match read_json(b, &config_dir.join(ALLOW_FILE)) {
            Config::Missing => return,
            Config::Bad {
                why,
                unread: not_read,
                ..
            } => {
                *unread |= not_read;
                Err(format!("{ALLOW_FILE}: {why}"))
            }
            Config::Read { loose: true, .. } => {
                Err(format!("{ALLOW_FILE} is writable by group or others"))
            }
            Config::Read { json, .. } => versioned(&json, "paths")
                .cloned()
                .ok_or_else(|| format!("{ALLOW_FILE}: not {{\"version\": 1, \"paths\": [...]}}")),
        };
        let paths = match read {
            Ok(paths) => paths,
            Err(why) => {
                self.warnings.push(format!("{why}; no file is opened"));
                self.fault = Some(why);
                return;
            }
        };
        for value in &paths {
            let Some(raw) = value.as_str() else {
                self.warnings
                    .push(format!("{ALLOW_FILE}: {value} is not a path: ignored"));
                continue;
            };
            match self.opt_in(b, home, raw) {
                Ok(path) => {
                    if !self.opt_ins.contains(&path) {
                        self.opt_ins.push(path);
                    }
                }
                Err(why) => self
                    .warnings
                    .push(format!("{ALLOW_FILE}: {raw}: {why}: ignored")),
            }
        }
    }

    /// One opt-in entry, canonical, or why it is ignored.
    fn opt_in(&mut self, b: &saman::Blocking, home: &Path, raw: &str) -> Result<PathBuf, String> {
        if raw.contains(['*', '?', '[']) {
            return Err("a glob opens nothing (name one file)".into());
        }
        let path = expand(home, raw);
        if !path.is_absolute() {
            return Err("not an absolute or ~ path".into());
        }
        let real = resolve(b, &path).ok_or("cannot be resolved")?;
        match eitri::fs::metadata(b, &real) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err("not a regular file (a folder opens nothing)".into()),
            Err(_) => {
                self.absent.push(real);
                return Err("no such file".into());
            }
        }
        match self.verdict(&real) {
            Verdict::Allowed => Err("outside ~/org (nothing to open)".into()),
            Verdict::Board => Err("the board is always read".into()),
            Verdict::Denied {
                tier: Tier::Hard, ..
            } => {
                self.warnings.push(format!(
                    "{ALLOW_FILE}: {raw}: in the hard tier: stays kept out"
                ));
                Ok(real)
            }
            Verdict::Denied { .. } | Verdict::OptedIn => Ok(real),
        }
    }
}

/// Every path a record carries: SOURCE's path, the path inside a path-form ID (`spec:/…`, `plan:/…`, `task:/…#n`,
/// `step:/…`, `ruling:/…`, `todo:/…`, `file:/…`), and `DATA.path`. A path-form id that is not absolute (`~/…`, a
/// relative path) is returned as it is, and `check` denies it.
pub fn paths_of(source: &Source, id: &str, data: &Value) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Source::File(path) | Source::Spec(path) = source {
        paths.push(path.clone());
    }
    for path in id_paths(id) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    // `data.path`, and an imported record's file (`data.records.file`: a revoked opt-in excises what was read of it)
    for path in [data.get("path"), data.pointer("/records/file")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(PathBuf::from)
    {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// Door 2 for `graph/import`: whether an imported record (its source string, id and data) may come in. An unknown
/// source form may not.
pub fn may_import(
    b: &saman::Blocking,
    deny: &DenyList,
    source: Option<&str>,
    id: &str,
    data: &Value,
) -> bool {
    record_passes(b, deny, source, id, data)
}

/// Door 5 for `graph/export`: whether a stored entity may leave the store. It is checked again at each export,
/// because the list may have grown since the entity came in (a new entry in the user's deny file).
pub fn may_export(
    b: &saman::Blocking,
    deny: &DenyList,
    source: Option<&str>,
    id: &str,
    data: &Value,
) -> bool {
    record_passes(b, deny, source, id, data)
}

/// A record passes when its source parses (no source: `Recorded`) and no path it carries is denied.
fn record_passes(
    b: &saman::Blocking,
    deny: &DenyList,
    source: Option<&str>,
    id: &str,
    data: &Value,
) -> bool {
    let source = match source {
        None => Some(Source::Recorded),
        Some(s) => Source::parse(s),
    };
    source.is_some_and(|s| !matches!(deny.check_record(b, &s, id, data), Verdict::Denied { .. }))
}

/// The id kinds whose id is `KIND:PATH`, and those whose id is `KIND:PATH#SUFFIX`.
const WHOLE_PATH_IDS: &[&str] = &["spec", "plan", "file"];
const SUFFIXED_PATH_IDS: &[&str] = &["task", "step", "ruling", "todo"];

/// The paths inside a path-form ID. A suffixed id gives the path before its first and before its last `#` (a file
/// name may hold a `#`); a job task (`task:JOB#N`) or a tracker task (`task:abc-1x2y3`) gives none.
fn id_paths(id: &str) -> Vec<PathBuf> {
    let Some((kind, rest)) = id.split_once(':') else {
        return Vec::new();
    };
    let suffixed = SUFFIXED_PATH_IDS.contains(&kind);
    if !(suffixed || WHOLE_PATH_IDS.contains(&kind)) {
        return Vec::new();
    }
    if !(rest.starts_with(['/', '~', '.']) || rest.contains('/')) {
        return Vec::new();
    }
    let mut paths = Vec::new();
    if suffixed {
        for cut in [rest.find('#'), rest.rfind('#')] {
            let path = PathBuf::from(&rest[..cut.unwrap_or(rest.len())]);
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    } else {
        paths.push(PathBuf::from(rest));
    }
    paths
}

fn denied(why: &str, tier: Tier) -> Verdict {
    Verdict::Denied {
        why: why.into(),
        tier,
    }
}

/// Hard over soft over the rest.
fn strictness(v: &Verdict) -> u8 {
    match v {
        Verdict::Denied {
            tier: Tier::Hard, ..
        } => 2,
        Verdict::Denied {
            tier: Tier::Soft, ..
        } => 1,
        _ => 0,
    }
}

/// Whether a part of a path under `~/org` is in call 19's hard tier (names fold case on every system).
fn hard_name(part: Component<'_>) -> bool {
    let Component::Normal(name) = part else {
        return false;
    };
    let name = name.to_string_lossy().to_lowercase();
    HARD_PATTERNS.iter().any(|p| name.starts_with(p))
}

/// PATH as the list compares it. One name can be written in two ways in Unicode (`é` as one letter, or `e` with a
/// mark), and the user sees one name: both are compared in the composed form. macOS volumes fold case by default too
/// (`cfg(target_os = "macos")`); Linux and Android tell the cases apart.
fn fold(path: &Path) -> Cow<'_, Path> {
    if cfg!(target_os = "macos") {
        let lower = path.to_string_lossy().to_lowercase();
        return Cow::Owned(PathBuf::from(composed(&lower).as_ref()));
    }
    match path.to_str().map(composed) {
        Some(Cow::Owned(other)) => Cow::Owned(PathBuf::from(other)),
        _ => Cow::Borrowed(path),
    }
}

/// TEXT in the composed Unicode form (NFC).
fn composed(text: &str) -> Cow<'_, str> {
    use unicode_normalization::UnicodeNormalization as _;
    if text.is_ascii() || unicode_normalization::is_nfc(text) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(text.nfc().collect())
    }
}

/// The name in DIR that is NAME in its other Unicode form; `None` for an ASCII name, which has no other, and when
/// there is none.
fn spelled(b: &saman::Blocking, dir: &Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
    let want = composed(name.to_str().filter(|n| !n.is_ascii())?).into_owned();
    eitri::fs::read_dir(b, dir)
        .ok()?
        .filter_map(Result::ok)
        .find(|e| e.file_name().to_str().is_some_and(|n| composed(n) == want))
        .map(|e| dir.join(e.file_name()))
}

/// PATH with every link resolved (`std::fs::canonicalize`). For a path that does not exist, the nearest existing
/// parent is canonicalized and the rest appended, a dangling link followed to its target. `None` for a link loop.
pub(crate) fn resolve(b: &saman::Blocking, path: &Path) -> Option<PathBuf> {
    resolve_at(b, path, 0)
}

fn resolve_at(b: &saman::Blocking, path: &Path, links: u32) -> Option<PathBuf> {
    if links > MAX_LINKS {
        return None;
    }
    if let Ok(real) = eitri::fs::canonicalize(b, path) {
        return Some(real);
    }
    let mut cur = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Prefix(_) | Component::RootDir => cur.push(part.as_os_str()),
            Component::CurDir => {}
            // CUR is canonical, or canonical plus parts that do not exist: neither ends in a link.
            Component::ParentDir => {
                cur.pop();
            }
            Component::Normal(name) => {
                let next = cur.join(name);
                cur = match eitri::fs::canonicalize(b, &next) {
                    Ok(real) => real,
                    Err(_) => match eitri::fs::read_link(b, &next) {
                        Ok(target) => resolve_at(b, &cur.join(target), links + 1)?,
                        // the name on the disk may be in the other Unicode form: the sandbox hides paths by bytes
                        Err(_) => match spelled(b, &cur, name) {
                            Some(found) => resolve_at(b, &found, links + 1)?,
                            None => next,
                        },
                    },
                };
            }
        }
    }
    Some(cur)
}

/// PATH with `.`, `..` and doubled slashes removed by text alone (the name a path was given by).
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            _ => out.push(part.as_os_str()),
        }
    }
    out
}

/// `~` and `~/…` are HOME; anything else is taken as written.
fn expand(home: &Path, raw: &str) -> PathBuf {
    match raw.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(raw),
    }
}

/// One entry of DENY_FILE, with a warning for an entry kept as it stands (fail closed). The error is the entry as written
/// and its problem, which names no path.
fn user_entry(
    b: &saman::Blocking,
    home: &Path,
    value: &Value,
) -> Result<(UserEntry, Option<String>), (String, &'static str)> {
    let kind = match value.get("kind").and_then(Value::as_str) {
        Some("file") => EntryKind::File,
        Some("folder") => EntryKind::Folder,
        Some("glob") => EntryKind::Glob,
        _ => return Err((value.to_string(), "the kind is not file, folder or glob")),
    };
    let Some(raw) = value.get("path").and_then(Value::as_str) else {
        return Err((value.to_string(), "no path"));
    };
    let bad = |why| (raw.to_string(), why);
    let path = expand(home, raw);
    if !path.is_absolute() {
        return Err(bad("not an absolute or ~ path"));
    }
    if kind == EntryKind::Glob {
        if raw.contains(['[', ']', '{', '}']) {
            return Err(bad("only * and ? are wildcards"));
        }
        let (Some(dir), Some(pattern)) = (path.parent(), path.file_name()) else {
            return Err(bad("no folder and pattern"));
        };
        if dir.to_string_lossy().contains(['*', '?']) {
            return Err(bad("wildcards only in the last part"));
        }
        let dir = resolve(b, dir).ok_or_else(|| bad("the folder cannot be resolved"))?;
        let path = dir.join(pattern);
        return Ok((UserEntry { kind, path }, None));
    }
    if raw.contains(['*', '?']) {
        return Err(bad("a wildcard outside a glob entry"));
    }
    let Some(real) = resolve(b, &path) else {
        let warning = format!("{raw}: cannot be resolved; kept as written");
        return Ok((UserEntry { kind, path }, Some(warning)));
    };
    let (kind, warning) = match (kind, eitri::fs::metadata(b, &real)) {
        // taken as the folder that it is: a folder can be a whole checkout, a file cannot
        (EntryKind::File, Ok(meta)) if meta.is_dir() => (
            EntryKind::Folder,
            Some(format!("{raw}: a folder, listed as a file")),
        ),
        (EntryKind::Folder, Ok(meta)) if !meta.is_dir() => {
            (kind, Some(format!("{raw}: not a folder")))
        }
        _ => (kind, None),
    };
    Ok((UserEntry { kind, path: real }, warning))
}

/// The names in DIR that PATTERN matches now (DIR itself when it cannot be read).
fn glob_matches(b: &saman::Blocking, dir: &Path, pattern: &str) -> Vec<PathBuf> {
    let pattern = fold(Path::new(pattern)).to_string_lossy().into_owned();
    match eitri::fs::read_dir(b, dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|e| wildcard(&pattern, &fold(Path::new(&e.file_name())).to_string_lossy()))
            .map(|e| dir.join(e.file_name()))
            .collect(),
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(_) => vec![dir.to_path_buf()],
    }
}

/// Whether NAME matches PATTERN, where `*` is any run of characters and `?` one character.
fn wildcard(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() && (p[i] == '?' || p[i] == n[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

/// A config file as read.
enum Config {
    Missing,
    /// AS_READ: what the file is with this problem ([`Broken::mark`]). UNREAD: the disk did not give the file, so the same
    /// file can be right at the next read.
    Bad {
        why: String,
        as_read: Vec<u8>,
        unread: bool,
    },
    /// LOOSE: group- or other-writable.
    Read {
        json: Value,
        as_read: Vec<u8>,
        loose: bool,
    },
}

fn read_json(b: &saman::Blocking, path: &Path) -> Config {
    // a file whose bytes are not read is known by its stamp
    let no_bytes = |why: String, unread: bool| Config::Bad {
        why,
        as_read: format!("{:?}", crate::privacy::stamp(b, path).ok()).into_bytes(),
        unread,
    };
    let refused = |why: &str| no_bytes(why.to_owned(), false);
    let failed = |e: std::io::Error| no_bytes(format!("cannot be read ({e})"), true);
    // Checked before opening, so a FIFO in its place never blocks the hub.
    match eitri::fs::metadata(b, path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Config::Missing,
        Err(e) => return failed(e),
        Ok(meta) if !meta.is_file() => return refused("not a regular file"),
        Ok(_) => {}
    }
    let file = match eitri::fs::open(b, path) {
        Ok(file) => file,
        Err(e) => return failed(e),
    };
    let meta = match file.metadata() {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return refused("not a regular file"),
        Err(e) => return failed(e),
    };
    let mut as_read = Vec::new();
    if let Err(e) = file.take(MAX_FILE + 1).read_to_end(&mut as_read) {
        return failed(e);
    }
    if as_read.len() as u64 > MAX_FILE {
        return refused("larger than 1 MiB");
    }
    match serde_json::from_slice(&as_read) {
        Ok(json) => Config::Read {
            json,
            as_read,
            loose: loose_mode(&meta),
        },
        Err(e) => Config::Bad {
            why: format!("not JSON ({e})"),
            as_read,
            unread: false,
        },
    }
}

/// JSON's KEY array when JSON is `{"version": 1, KEY: [...]}`.
fn versioned<'a>(json: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    (json.get("version").and_then(Value::as_u64) == Some(1))
        .then(|| json.get(key).and_then(Value::as_array))
        .flatten()
}

/// Group- or other-writable (Linux, macOS and Android are all `unix`).
#[cfg(unix)]
fn loose_mode(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o022 != 0
}

#[cfg(not(unix))]
fn loose_mode(_: &fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    mod checkouts;

    /// A temp HOME and config dir; nothing here reaches the real `~`. Files are fixtures, never read.
    struct Home {
        _dir: tempfile::TempDir,
        home: PathBuf,
        config: PathBuf,
    }

    impl Home {
        fn new(b: &saman::Blocking) -> Home {
            let dir = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
            let (home, config) = (root.join("home"), root.join("config"));
            eitri::fs::create_dir_all(b, &home).unwrap();
            eitri::fs::create_dir_all(b, &config).unwrap();
            Home {
                _dir: dir,
                home,
                config,
            }
        }

        fn sub(&self, s: &str) -> String {
            s.replace("$HOME", self.home.to_str().unwrap())
        }

        fn path(&self, s: &str) -> PathBuf {
            PathBuf::from(self.sub(s))
        }

        fn file(&self, b: &saman::Blocking, rel: &str) {
            let path = self.home.join(rel);
            eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
            eitri::replace_file(b, &path, b"fixture\n").unwrap();
        }

        fn dir(&self, b: &saman::Blocking, rel: &str) {
            eitri::fs::create_dir_all(b, self.home.join(rel)).unwrap();
        }

        fn link(&self, b: &saman::Blocking, at: &str, to: &str) {
            let path = self.home.join(at);
            eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
            eitri::fs::symlink(b, self.sub(to), path).unwrap();
        }

        fn config_file(&self, b: &saman::Blocking, name: &str, text: &str, mode: u32) {
            let path = self.config.join(name);
            eitri::replace_file(b, &path, self.sub(text).as_bytes()).unwrap();
            eitri::fs::set_permissions(b, &path, fs::Permissions::from_mode(mode)).unwrap();
        }

        fn allow(&self, b: &saman::Blocking, paths: &[&str]) {
            let text = json!({"version": 1, "paths": paths}).to_string();
            self.config_file(b, ALLOW_FILE, &text, 0o600);
        }

        fn deny(&self, b: &saman::Blocking, entries: Value) {
            let text = json!({"version": 1, "entries": entries}).to_string();
            self.config_file(b, DENY_FILE, &text, 0o600);
        }

        fn load(&self, b: &saman::Blocking) -> DenyList {
            DenyList::load(b, &self.home, &self.config)
        }
    }

    fn fixtures(b: &saman::Blocking) -> PathBuf {
        // eitri refuses a link in any component of a path: the checkout's own are resolved first
        eitri::fs::canonicalize(b, env!("CARGO_MANIFEST_DIR"))
            .unwrap()
            .join("../../../test/fixtures")
    }

    fn strs<'a>(case: &'a Value, key: &str) -> Vec<&'a str> {
        case.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| v.as_str().unwrap()).collect())
            .unwrap_or_default()
    }

    fn config_of(b: &saman::Blocking, h: &Home, case: &Value, key: &str, name: &str) {
        let Some(spec) = case.get(key) else { return };
        let mode = spec.get("mode").and_then(Value::as_str).unwrap_or("600");
        let text = match (spec.get("json"), spec.get("raw").and_then(Value::as_str)) {
            (Some(json), _) => json.to_string(),
            (None, Some(raw)) => raw.to_string(),
            (None, None) => panic!("{key} without json or raw"),
        };
        h.config_file(b, name, &text, u32::from_str_radix(mode, 8).unwrap());
    }

    fn verdict_name(v: &Verdict) -> (&'static str, Option<&'static str>) {
        match v {
            Verdict::Allowed => ("allowed", None),
            Verdict::Board => ("board", None),
            Verdict::OptedIn => ("opted-in", None),
            Verdict::Denied {
                tier: Tier::Hard, ..
            } => ("denied", Some("hard")),
            Verdict::Denied {
                tier: Tier::Soft, ..
            } => ("denied", Some("soft")),
        }
    }

    /// One case of the shared table; `Err` says what differed.
    fn run_case(b: &saman::Blocking, case: &Value) -> Result<(), String> {
        let h = Home::new(b);
        for rel in strs(case, "dirs") {
            h.dir(b, rel);
        }
        for rel in strs(case, "files") {
            h.file(b, rel);
        }
        for pair in case
            .get("links")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            h.link(b, pair[0].as_str().unwrap(), pair[1].as_str().unwrap());
        }
        config_of(b, &h, case, "deny", DENY_FILE);
        config_of(b, &h, case, "allow", ALLOW_FILE);
        let list = h.load(b);
        let want_verdict = case["verdict"].as_str().unwrap();
        let want_tier = case.get("tier").and_then(Value::as_str);
        let mut got = Vec::new();
        if let Some(path) = case.get("check").and_then(Value::as_str) {
            let (v, t) = verdict_name(&list.check(b, &h.path(path)));
            if (v, t) != (want_verdict, want_tier) {
                got.push(format!("check: {v} {t:?}"));
            }
        }
        if let Some(root) = case.get("root").and_then(Value::as_str) {
            let want: Vec<PathBuf> = strs(case, "contains").iter().map(|p| h.path(p)).collect();
            match (list.check_root(b, &h.path(root)), want_verdict) {
                (RootVerdict::Allowed, "allowed") | (RootVerdict::Denied { .. }, "denied") => {}
                (RootVerdict::Contains { denied }, "contains") if denied == want => {}
                (other, _) => got.push(format!("root: {other:?}")),
            }
        }
        if let Some(record) = case.get("record") {
            let source = h.sub(record["source"].as_str().unwrap());
            let id = h.sub(record["id"].as_str().unwrap());
            let data: Value =
                serde_json::from_str(&h.sub(&record.get("data").unwrap_or(&json!({})).to_string()))
                    .unwrap();
            let verdict = match Source::parse(&source) {
                None => denied("unknown source form", Tier::Hard),
                Some(source) => {
                    if let Some(n) = case.get("paths").and_then(Value::as_u64) {
                        let paths = paths_of(&source, &id, &data);
                        if paths.len() as u64 != n {
                            got.push(format!("paths_of: {paths:?}"));
                        }
                    }
                    list.check_record(b, &source, &id, &data)
                }
            };
            let (v, t) = verdict_name(&verdict);
            if (v, t) != (want_verdict, want_tier) {
                got.push(format!("record: {v} {t:?}"));
            }
        }
        let warnings = case.get("warnings").and_then(Value::as_u64).unwrap_or(0);
        if list.warnings().len() as u64 != warnings {
            got.push(format!("warnings: {:?}", list.warnings()));
        }
        if got.is_empty() {
            Ok(())
        } else {
            Err(got.join("; "))
        }
    }

    #[test]
    fn every_case_in_the_shared_table() {
        saman::entry(|b| {
            let text =
                eitri::read_string(b, &fixtures(b).join("deny-cases.json"), 1 << 20).unwrap();
            let table: Value = serde_json::from_str(&text).unwrap();
            let mut wrong = Vec::new();
            let mut ran = 0;
            for case in table["cases"].as_array().unwrap() {
                if let Some(os) = case.get("os").and_then(Value::as_str)
                    && os != std::env::consts::OS
                {
                    continue;
                }
                ran += 1;
                if let Err(why) = run_case(b, case) {
                    wrong.push(format!("{}: {why}", case["name"]));
                }
            }
            assert!(ran > 40, "only {ran} cases ran");
            assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        })
        .unwrap();
    }

    #[test]
    fn an_opt_in_never_lifts_the_hard_list() {
        saman::entry(|b| {
            let h = Home::new(b);
            for rel in [
                "org/notes.org",
                "org/Journal-2026.org",
                "org/personal/x.md",
                "org/reading.org",
            ] {
                h.file(b, rel);
            }
            h.deny(b, json!([{"kind": "file", "path": "~/org/reading.org"}]));
            let opted = [
                "$HOME/org/notes.org",
                "$HOME/org/Journal-2026.org",
                "$HOME/org/personal/x.md",
                "$HOME/org/reading.org",
            ];
            h.allow(b, &opted);
            let list = h.load(b);
            // kept, so only the order of the checks keeps them out
            assert_eq!(list.opt_ins().len(), 4, "{:?}", list.warnings());
            assert_eq!(list.warnings().len(), 4);
            for path in opted {
                assert!(
                    matches!(
                        list.check(b, &h.path(path)),
                        Verdict::Denied {
                            tier: Tier::Hard,
                            ..
                        }
                    ),
                    "{path}"
                );
            }
        })
        .unwrap();
    }

    #[test]
    fn an_opt_in_of_a_directory_is_ignored() {
        saman::entry(|b| {
            let h = Home::new(b);
            h.file(b, "org/sub/x.md");
            h.allow(b, &["$HOME/org/sub/", "$HOME/org/sub", "~/org/sub"]);
            let list = h.load(b);
            assert!(list.opt_ins().is_empty());
            assert_eq!(list.warnings().len(), 3, "{:?}", list.warnings());
            assert!(
                list.warnings()
                    .iter()
                    .all(|w| w.contains("not a regular file"))
            );
            assert_eq!(
                list.check(b, &h.path("$HOME/org/sub/x.md")),
                denied("personal notes (under ~/org)", Tier::Soft)
            );
        })
        .unwrap();
    }

    #[test]
    fn a_glob_is_ignored() {
        saman::entry(|b| {
            let h = Home::new(b);
            h.file(b, "org/reading.org");
            h.allow(
                b,
                &[
                    "$HOME/org/*.org",
                    "$HOME/org/reading.or?",
                    "$HOME/org/[r]eading.org",
                ],
            );
            let list = h.load(b);
            assert!(list.opt_ins().is_empty());
            assert_eq!(list.warnings().len(), 3, "{:?}", list.warnings());
            assert!(matches!(
                list.check(b, &h.path("$HOME/org/reading.org")),
                Verdict::Denied {
                    tier: Tier::Soft,
                    ..
                }
            ));
        })
        .unwrap();
    }

    #[test]
    fn paths_of_finds_every_path() {
        let plan = PathBuf::from("/w/proj/plan.md");
        let source = Source::File(plan.clone());
        let got = paths_of(
            &source,
            "task:/w/proj/plan.md#3",
            &json!({"path": "/w/org/x.md"}),
        );
        assert_eq!(got, vec![plan.clone(), PathBuf::from("/w/org/x.md")]);
        // a plan whose entity id names another file
        let got = paths_of(&source, "spec:/w/org/notes.org", &json!({}));
        assert_eq!(got, vec![plan.clone(), PathBuf::from("/w/org/notes.org")]);
        // the spec source and the spec id
        let spec = Source::parse("spec /w/org/s.md").unwrap();
        assert_eq!(
            paths_of(&spec, "spec:/w/org/s.md", &Value::Null),
            vec![PathBuf::from("/w/org/s.md")]
        );
        // every path-form kind; a `#` in a file name gives both cuts
        for (id, want) in [
            ("plan:/w/p.md", vec!["/w/p.md"]),
            ("file:/w/a#b.md", vec!["/w/a#b.md"]),
            ("step:/w/p.md#3.1", vec!["/w/p.md"]),
            ("ruling:/w/p.md#2", vec!["/w/p.md"]),
            ("todo:/w/org/board.org#AB-1", vec!["/w/org/board.org"]),
            ("task:/w/a#b.md#4", vec!["/w/a", "/w/a#b.md"]),
            ("spec:~/org/notes.org", vec!["~/org/notes.org"]),
            ("task:JOB#4", vec![]),
            ("task:drg-1x2y3", vec![]),
            ("decision:42", vec![]),
        ] {
            let want: Vec<PathBuf> = want.into_iter().map(PathBuf::from).collect();
            assert_eq!(paths_of(&Source::Commit, id, &json!({})), want, "{id}");
        }
        // data.path that is not a string carries no path
        assert!(paths_of(&Source::Recorded, "task:x-1", &json!({"path": 3})).is_empty());
        // an imported record's file (`paths-of-finds-a-records-file`)
        assert_eq!(
            paths_of(
                &Source::Recorded,
                "spec:rec-1-2",
                &json!({"records": {"file": "/w/org/reading.org", "kind": "specs"}})
            ),
            vec![PathBuf::from("/w/org/reading.org")]
        );
    }

    #[test]
    fn an_unknown_source_form_is_denied() {
        saman::entry(|b| {
            assert_eq!(Source::parse("commit"), Some(Source::Commit));
            assert_eq!(Source::parse("branch"), Some(Source::Branch));
            assert_eq!(Source::parse("recorded"), Some(Source::Recorded));
            assert_eq!(
                Source::parse("spec /w/s.md"),
                Some(Source::Spec("/w/s.md".into()))
            );
            assert_eq!(
                Source::parse("/w/p.md"),
                Some(Source::File("/w/p.md".into()))
            );
            for s in [
                "",
                "notes.org",
                "org/notes.org",
                "~/org/notes.org",
                "spec org/notes.org",
                "spec ",
                "Commit",
            ] {
                assert_eq!(Source::parse(s), None, "{s:?}");
            }
            // a relative path that reaches a door anyway is denied
            let h = Home::new(b);
            let list = h.load(b);
            let source = Source::File("org/notes.org".into());
            assert!(matches!(
                list.check_record(b, &source, "x:1", &Value::Null),
                Verdict::Denied {
                    tier: Tier::Hard,
                    ..
                }
            ));
        })
        .unwrap();
    }

    #[test]
    fn user_entries_of_each_kind_are_hard() {
        saman::entry(|b| {
            let h = Home::new(b);
            for rel in [
                "docs/private.txt",
                "docs/vault/a/b.txt",
                "docs/k.secret",
                "docs/plain.txt",
                "org/x.md",
            ] {
                h.file(b, rel);
            }
            h.deny(
                b,
                json!([
                    {"kind": "file", "path": "~/docs/private.txt"},
                    {"kind": "folder", "path": "$HOME/docs/vault"},
                    {"kind": "glob", "path": "~/docs/*.secret"},
                ]),
            );
            let list = h.load(b);
            assert!(list.warnings().is_empty(), "{:?}", list.warnings());
            assert_eq!(list.user_entries().len(), 3);
            for path in [
                "$HOME/docs/private.txt",
                "$HOME/docs/vault/a/b.txt",
                "$HOME/docs/k.secret",
                "$HOME/docs/new.secret",
            ] {
                assert!(
                    matches!(
                        list.check(b, &h.path(path)),
                        Verdict::Denied {
                            tier: Tier::Hard,
                            ..
                        }
                    ),
                    "{path}"
                );
            }
            assert_eq!(
                list.check(b, &h.path("$HOME/docs/plain.txt")),
                Verdict::Allowed
            );
            assert!(matches!(
                list.check(b, &h.path("$HOME/org/x.md")),
                Verdict::Denied {
                    tier: Tier::Soft,
                    ..
                }
            ));
        })
        .unwrap();
    }

    #[test]
    fn a_broken_deny_file_keeps_the_built_ins_and_opens_nothing() {
        saman::entry(|b| {
            let h = Home::new(b);
            h.file(b, "org/notes.org");
            h.file(b, "org/reading.org");
            h.allow(b, &["$HOME/org/reading.org"]);
            for text in [
                "{not json",
                r#"{"version": 2, "entries": []}"#,
                r#"{"version": 1, "entries": [{"kind": "allow", "path": "~/org/notes.org"}]}"#,
            ] {
                h.config_file(b, DENY_FILE, text, 0o600);
                let list = h.load(b);
                assert!(list.opt_ins().is_empty(), "{text}");
                assert_eq!(list.warnings().len(), 2, "{text}: {:?}", list.warnings());
                assert!(matches!(
                    list.check(b, &h.path("$HOME/org/notes.org")),
                    Verdict::Denied {
                        tier: Tier::Hard,
                        ..
                    }
                ));
                assert!(matches!(
                    list.check(b, &h.path("$HOME/org/reading.org")),
                    Verdict::Denied {
                        tier: Tier::Soft,
                        ..
                    }
                ));
            }
        })
        .unwrap();
    }

    #[test]
    fn an_entry_hides_the_same_name_in_its_other_unicode_form() {
        saman::entry(|b| {
            let h = Home::new(b);
            let (one, two) = ("caf\u{e9}", "cafe\u{301}");
            h.dir(b, &format!("files/{two}"));
            h.file(b, &format!("files/{two}/a.txt"));
            h.file(b, &format!("files/{one}.txt"));
            h.file(b, &format!("glob/{two}.env"));
            h.deny(
                b,
                json!([
                    {"kind": "folder", "path": format!("~/files/{one}")},
                    {"kind": "file", "path": format!("~/files/{two}.txt")},
                    {"kind": "glob", "path": format!("~/glob/{one}*")},
                ]),
            );
            let list = h.load(b);
            for hidden in [
                format!("files/{one}/a.txt"),
                format!("files/{two}/a.txt"),
                format!("files/{one}.txt"),
                format!("files/{two}.txt"),
                format!("glob/{two}.env"),
            ] {
                let at = h.home.join(&hidden);
                assert!(list.refusal(b, &at).is_some(), "{hidden}");
            }
            assert!(list.refusal(b, &h.home.join("files/cafe/a.txt")).is_none());
            // the folder entry names the folder that is on the disk
            assert!(
                list.user.iter().any(|e| e.path.ends_with(two)),
                "{:?}",
                list.user
            );
        })
        .unwrap();
    }

    #[test]
    fn wildcards_match_one_name() {
        for (pattern, name, want) in [
            ("*.secret", "a.secret", true),
            ("*.secret", ".secret", true),
            ("*.secret", "a.secret.bak", false),
            ("diary-??", "diary-01", true),
            ("diary-??", "diary-1", false),
            ("*a*b*", "xxaybz", true),
            ("*a*b*", "xxbya", false),
            ("plain", "plain", true),
            ("plain", "plainer", false),
        ] {
            assert_eq!(wildcard(pattern, name), want, "{pattern} {name}");
        }
    }

    /// Whether a list can deny something under a root, and whether two lists can differ there: by the user's entries, a
    /// glob by its folder; an opt-in moves nothing, and an entry elsewhere does not touch the root.
    #[test]
    fn a_list_says_which_roots_it_and_a_change_of_it_touch() {
        saman::entry(|b| {
            let h = Home::new(b);
            for rel in ["org/reading.org", "a/den/x.md", "b/y.md"] {
                h.file(b, rel);
            }
            let (a, other) = (h.path("$HOME/a"), h.path("$HOME/b"));
            let none = h.load(b);
            assert!(!none.reaches(b, &a) && none.reaches(b, &h.path("$HOME")));
            for entry in [
                json!([{"kind": "file", "path": "~/a/den/x.md"}]),
                json!([{"kind": "folder", "path": "~/a/den"}]),
                json!([{"kind": "folder", "path": "~/a"}]),
                json!([{"kind": "glob", "path": "~/a/den/x*"}]),
            ] {
                h.deny(b, entry.clone());
                let list = h.load(b);
                assert!(list.reaches(b, &a), "{entry}");
                assert!(!list.reaches(b, &other), "{entry}");
                assert!(list.moved_under(b, &none, &a), "added: {entry}");
                assert!(none.moved_under(b, &list, &a), "taken away: {entry}");
                assert!(!list.moved_under(b, &none, &other), "{entry}");
                assert!(!list.moved_under(b, &h.load(b), &a), "the same: {entry}");
            }
            h.deny(b, json!([]));
            h.allow(b, &["$HOME/org/reading.org"]);
            assert!(!h.load(b).moved_under(b, &none, &h.path("$HOME")));
        })
        .unwrap();
    }

    /// A hidden file that the hub writes beside a mirror has the text of its file, so it is never more open than its file:
    /// under an entry for the file alone, a glob, an entry for the file that a link leads to, and the hidden file of a
    /// hidden file. A name that only looks like one, and the hidden file of an open file, are judged as any name.
    #[test]
    fn a_hidden_file_of_a_mirror_is_never_more_open_than_its_file() {
        saman::entry(|b| {
            let h = Home::new(b);
            for rel in ["a/x.md", "a/y.txt", "c/real.md", "org/reading.org"] {
                h.file(b, rel);
            }
            h.link(b, "a/link.md", "$HOME/c/real.md");
            h.deny(
                b,
                json!([
                    {"kind": "file", "path": "~/a/x.md"},
                    {"kind": "glob", "path": "~/a/*.txt"},
                    {"kind": "file", "path": "~/c/real.md"},
                ]),
            );
            let list = h.load(b);
            for rel in [
                "a/.x.md.mirror-swap",
                "a/.x.md.mirror-save-1",
                "a/.x.md.mirror-save-27",
                "a/.y.txt.mirror-swap",
                "a/.link.md.mirror-save-1",
                "a/..x.md.mirror-save-1.mirror-swap",
            ] {
                let at = h.path(&format!("$HOME/{rel}"));
                assert!(list.refusal(b, &at).is_some(), "{rel} is open");
            }
            for rel in [
                "a/.z.md.mirror-swap",
                "a/x.md.mirror-swap",
                "a/.x.md.mirror-save-",
                "a/.x.md.mirror-save-1b",
                "a/.mirror-swap",
            ] {
                let at = h.path(&format!("$HOME/{rel}"));
                assert_eq!(list.check(b, &at), Verdict::Allowed, "{rel}");
            }

            // an opt-in opens the one file that it names, and the hidden file stays under the rule of its folder
            h.deny(b, json!([]));
            h.allow(b, &["$HOME/org/reading.org"]);
            let list = h.load(b);
            let hidden = h.path("$HOME/org/.reading.org.mirror-save-1");
            assert!(list.refusal(b, &hidden).is_some());
        })
        .unwrap();
    }

    /// A reader asks about a path only when an entry of the list is near it, and an entry is near the hidden files of its
    /// file.
    #[test]
    fn a_deny_entry_is_near_the_hidden_files_of_its_file() {
        saman::entry(|b| {
            let h = Home::new(b);
            h.file(b, "a/x.md");
            h.deny(b, json!([{"kind": "file", "path": "~/a/x.md"}]));
            let list = h.load(b);
            assert!(list.reaches(b, &h.path("$HOME/a/.x.md.mirror-swap")));
            assert!(list.reaches(b, &h.path("$HOME/a/.x.md.mirror-save-1")));
            assert!(!list.reaches(b, &h.path("$HOME/a/.z.md.mirror-swap")));
        })
        .unwrap();
    }

    /// The hub's list tells its followers of a list that says something else, and not of the same list read again.
    #[test]
    fn a_follower_hears_of_another_list_and_not_of_the_same_one() {
        saman::entry(|b| {
            let h = Home::new(b);
            h.file(b, "a/x.md");
            let shared = SharedDeny::new(h.load(b));
            let (first, changes) = (shared.held().now(), shared.changes());
            shared.set(Arc::new(h.load(b)));
            assert!(!changes.has_changed().unwrap());
            assert!(Arc::ptr_eq(&first, &shared.held().now()));

            h.deny(b, json!([{"kind": "file", "path": "~/a/x.md"}]));
            shared.set(Arc::new(h.load(b)));
            assert!(changes.has_changed().unwrap());
            assert!(
                shared
                    .held()
                    .now()
                    .refusal(b, &h.path("$HOME/a/x.md"))
                    .is_some()
            );
        })
        .unwrap();
    }

    /// A deny file that cannot be read, or one bad entry of it, is an error for the search, which names no path; work that
    /// runs on keeps the last whole list. A missing file, a file that others may write and an entry kept as written are none.
    #[test]
    fn a_deny_file_with_a_problem_is_an_error_for_the_search_until_it_is_right() {
        saman::entry(|b| {
            let h = Home::new(b);
            h.file(b, "a/x.md");
            let shared = SharedDeny::new(h.load(b));
            assert!(shared.held().search().is_ok(), "no file");
            let entry = json!({"kind": "file", "path": "~/a/x.md"});
            h.deny(b, json!([entry, {"kind": "file", "path": "~/gone/y.md"}]));
            shared.set(Arc::new(h.load(b)));
            let whole = shared.held().search().unwrap();
            let named = h.path("$HOME/a/x.md");
            assert!(whole.refusal(b, &named).is_some());

            let bad = json!({"kind": "flie", "path": "~/a/x.md"});
            let one = json!({"version": 1, "entries": [entry, bad]}).to_string();
            let five = json!({"version": 1, "entries": [bad, bad, bad, bad, bad]}).to_string();
            for (text, says) in [
                ("{not json", "not JSON"),
                (r#"{"version": 2, "entries": []}"#, "not {\"version\": 1"),
                (&*one, "entry 2: the kind is not file, folder or glob"),
                (&*five, "; and 2 more"),
            ] {
                h.config_file(b, DENY_FILE, text, 0o600);
                shared.set(Arc::new(h.load(b)));
                let e = shared.held().search().unwrap_err().to_string();
                assert!(e.starts_with(DENY_FILE) && e.contains(says), "{e}");
                assert!(!e.contains("x.md"), "{e}");
                assert!(
                    Arc::ptr_eq(&shared.held().after().last_whole(), &whole),
                    "{text}"
                );
            }

            let text = json!({"version": 1, "entries": [entry]}).to_string();
            h.config_file(b, DENY_FILE, &text, 0o666);
            shared.set(Arc::new(h.load(b)));
            assert!(shared.held().search().unwrap().refusal(b, &named).is_some());
        })
        .unwrap();
    }

    /// A deny file that goes away while the hub runs had entries that nobody knows any more (an editor may be writing it
    /// again), so it is a problem until a file is there again, an empty list too. The error says how many entries, no path. A
    /// file that was never there, or that kept nothing out, is none.
    #[test]
    fn a_deny_file_that_goes_away_is_an_error_for_the_search_until_a_file_is_there() {
        saman::entry(|b| {
            let h = Home::new(b);
            h.file(b, "a/x.md");
            let named = h.path("$HOME/a/x.md");
            let away = |shared: &SharedDeny| {
                eitri::fs::remove_file(b, h.config.join(DENY_FILE)).unwrap();
                shared.set(Arc::new(h.load(b)));
            };
            let shared = SharedDeny::new(h.load(b));
            h.deny(b, json!([]));
            shared.set(Arc::new(h.load(b)));
            away(&shared);
            assert!(shared.held().search().is_ok(), "it kept nothing out");

            h.deny(b, json!([{"kind": "file", "path": "~/a/x.md"}]));
            shared.set(Arc::new(h.load(b)));
            away(&shared);
            let gone = shared.held().search().unwrap_err();
            let e = gone.to_string();
            assert!(
                e.contains("is gone, and it had 1 entry") && !e.contains("x.md"),
                "{e}"
            );
            assert!(
                e.contains("empty list") && e.contains("start the hub again"),
                "{e}"
            );
            // looked at again while it is away: the same problem, and nobody is told
            let changes = shared.changes();
            shared.set(Arc::new(h.load(b)));
            assert!(!changes.has_changed().unwrap());
            assert_eq!(shared.held().search().unwrap_err(), gone);

            // the bypass holds to the list that went
            assert!(shared.bypass(gone.mark()));
            let list = shared.held().search().unwrap();
            assert_eq!(list.bypassed().unwrap().1, Holds::LastWhole);
            assert!(list.refusal(b, &named).is_some());

            h.deny(b, json!([]));
            shared.set(Arc::new(h.load(b)));
            assert_eq!(shared.state(), DenyState::InForce);
            assert!(shared.held().search().unwrap().refusal(b, &named).is_none());

            // a file with a problem goes: what it kept out is not known either
            h.config_file(b, DENY_FILE, "{", 0o600);
            shared.set(Arc::new(h.load(b)));
            away(&shared);
            let e = shared.held().search().unwrap_err().to_string();
            assert!(e.contains("is gone, and it had a problem before"), "{e}");
        })
        .unwrap();
    }

    /// The list of the work graph's doors: with a problem of the deny file, or with the file away, every path is denied and
    /// a record file waits. The bypass opens them as it opens the search, and the entries that hold still deny.
    #[test]
    fn the_doors_of_the_graph_deny_every_path_while_the_deny_file_has_a_problem() {
        saman::entry(|b| {
            let h = Home::new(b);
            h.file(b, "a/x.md");
            h.file(b, "a/y.md");
            let (x, y) = (h.path("$HOME/a/x.md"), h.path("$HOME/a/y.md"));
            let entry = json!({"kind": "file", "path": "~/a/x.md"});
            h.deny(b, json!([entry]));
            let shared = SharedDeny::new(h.load(b));
            let doors = |shared: &SharedDeny| {
                let list = shared.held().door();
                (list.file(b, &x), list.file(b, &y), list.closed().is_some())
            };
            let right = (FileDoor::Denied, FileDoor::Open, false);
            assert_eq!(doors(&shared), right);

            for away in [false, true] {
                if away {
                    eitri::fs::remove_file(b, h.config.join(DENY_FILE)).unwrap();
                } else {
                    let bad = json!({"kind": "flie", "path": "~/a/y.md"});
                    h.deny(b, json!([entry, bad]));
                }
                shared.set(Arc::new(h.load(b)));
                assert_eq!(
                    doors(&shared),
                    (FileDoor::Waits, FileDoor::Waits, true),
                    "away: {away}"
                );
                let said = shared.held().door().refusal(b, &y).unwrap();
                assert!(said.starts_with(DENY_FILE), "{said}");
                assert!(!said.contains("y.md") && !said.contains("x.md"), "{said}");

                assert!(shared.bypass(shared.held().search().unwrap_err().mark()));
                let list = shared.held().door();
                assert!(list.closed().is_none() && list.refusal(b, &y).is_none());
                assert!(list.refusal(b, &x).is_some(), "away: {away}");

                h.deny(b, json!([entry]));
                shared.set(Arc::new(h.load(b)));
                assert_eq!(doors(&shared), right);
            }
        })
        .unwrap();
    }

    /// The user's bypass opens as little as it can: the good entries hold, else the last whole list, else the built-ins; the
    /// opt-ins stay dropped. It is for the one problem that the user saw, and it ends with it.
    #[test]
    fn a_bypass_is_for_the_problem_that_the_user_saw_and_keeps_what_it_can() {
        saman::entry(|b| {
            let h = Home::new(b);
            for rel in ["a/x.md", "a/y.md", "org/reading.org", "org/notes.org"] {
                h.file(b, rel);
            }
            h.allow(b, &["$HOME/org/reading.org"]);
            let entry = |name: &str| json!({"kind": "file", "path": format!("~/a/{name}")});
            let bad = json!({"kind": "flie", "path": "~/a/y.md"});
            let denies = |list: &DenyList, rel: &str| {
                list.refusal(b, &h.path(&format!("$HOME/{rel}"))).is_some()
            };
            let broken = |shared: &SharedDeny, text: &str| {
                h.config_file(b, DENY_FILE, text, 0o600);
                shared.set(Arc::new(h.load(b)));
                shared.held().search().unwrap_err().mark().to_string()
            };

            // no list without a problem yet: the built-ins
            let shared = SharedDeny::new(h.load(b));
            h.config_file(b, DENY_FILE, "{", 0o600);
            let none = SharedDeny::new(h.load(b));
            assert!(none.bypass(none.held().search().unwrap_err().mark()));
            let list = none.held().search().unwrap();
            assert_eq!(list.bypassed().unwrap().1, Holds::BuiltIns);
            assert!(!denies(&list, "a/x.md") && denies(&list, "org/notes.org"));

            h.deny(b, json!([entry("x.md")]));
            shared.set(Arc::new(h.load(b)));
            assert!(!denies(&shared.held().search().unwrap(), "org/reading.org"));

            // the file cannot be parsed: the last whole list, less the opt-ins
            let first = broken(&shared, "{");
            let changes = shared.changes();
            assert!(!shared.bypass("another") && !changes.has_changed().unwrap());
            assert!(shared.bypass(&first) && changes.has_changed().unwrap());
            let list = shared.held().search().unwrap();
            assert_eq!(list.bypassed().unwrap().1, Holds::LastWhole);
            assert!(denies(&list, "a/x.md") && denies(&list, "org/reading.org"));
            assert!(list.moved_under(b, &shared.held().now(), &h.path("$HOME/a")));

            // another file moved and the problem is the same one: it goes on
            h.allow(b, &[]);
            shared.set(Arc::new(h.load(b)));
            assert!(matches!(shared.state(), DenyState::Bypassed(..)));

            // another problem: stopped, and the old mark starts nothing
            let text = json!({"version": 1, "entries": [entry("x.md"), bad]}).to_string();
            let second = broken(&shared, &text);
            assert!(!shared.bypass(&first));
            assert!(matches!(
                shared.state(),
                DenyState::Stopped(_, Holds::GoodEntries)
            ));
            assert!(shared.bypass(&second));
            let list = shared.held().search().unwrap();
            assert!(denies(&list, "a/x.md") && !denies(&list, "a/y.md"));
            assert!(Arc::ptr_eq(&shared.held().after().last_whole(), &list));
            shared.end_bypass();
            assert!(shared.held().search().is_err());

            // the file is right: no bypass is left, and none can start
            assert!(shared.bypass(&second));
            h.deny(b, json!([entry("x.md"), entry("y.md")]));
            shared.set(Arc::new(h.load(b)));
            assert_eq!(shared.state(), DenyState::InForce);
            assert!(denies(&shared.held().search().unwrap(), "a/y.md"));
            assert!(!shared.bypass(&second));
        })
        .unwrap();
    }

    /// What the user's two files can be, as numbers: entries by the names of [`NAMES`], the opt-ins, and a problem.
    #[derive(Clone, Debug)]
    struct Files {
        entries: Vec<(usize, usize)>,
        opt_ins: Vec<usize>,
        /// None; a bad entry; a file that is not JSON; a file that went away.
        problem: usize,
        bypass: bool,
    }

    const NAMES: &[&str] = &[
        "a/x.md",
        "a/deep/y.md",
        "a",
        "b/z.md",
        "org/reading.org",
        "org/notes.org",
        "org/board.org",
        "org/gone.org",
    ];

    fn files() -> impl Strategy<Value = Files> {
        (
            proptest::collection::vec((0..3usize, 0..NAMES.len()), 0..5),
            proptest::collection::vec(0..NAMES.len(), 0..3),
            0..4usize,
            any::<bool>(),
        )
            .prop_map(|(entries, opt_ins, problem, bypass)| Files {
                entries,
                opt_ins,
                problem,
                bypass,
            })
    }

    /// The hub's list for FILES, after a first list that had no problem when an entry of it is to be the last whole one.
    fn hub_of(b: &saman::Blocking, h: &Home, files: &Files) -> SharedDeny {
        for name in NAMES {
            if !["a", "org/gone.org"].contains(name) {
                h.file(b, name);
            }
        }
        let paths: Vec<_> = files.opt_ins.iter().map(|&n| NAMES[n]).collect();
        let paths: Vec<_> = paths.iter().map(|n| format!("$HOME/{n}")).collect();
        h.allow(b, &paths.iter().map(String::as_str).collect::<Vec<_>>());
        let mut entries: Vec<_> = files
            .entries
            .iter()
            .map(|&(kind, name)| match kind {
                0 => json!({"kind": "file", "path": format!("~/{}", NAMES[name])}),
                1 => json!({"kind": "folder", "path": format!("~/{}", NAMES[name])}),
                _ => json!({"kind": "glob", "path": "~/a/*.md"}),
            })
            .collect();
        h.deny(b, json!(entries));
        let shared = SharedDeny::new(h.load(b));
        match files.problem {
            0 => return shared,
            1 => {
                entries.push(json!({"kind": "flie", "path": "~/a/x.md"}));
                h.deny(b, json!(entries));
            }
            2 => h.config_file(b, DENY_FILE, "{", 0o600),
            _ => eitri::fs::remove_file(b, h.config.join(DENY_FILE)).unwrap(),
        }
        shared.set(Arc::new(h.load(b)));
        if files.bypass
            && let Err(why) = shared.held().search()
        {
            assert!(shared.bypass(why.mark()));
        }
        shared
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// The search's process has the list that its hub has: the same state, and for each door the same verdict of each path
        /// and each root, with the same reason. Catches: an entry, an opt-in, a problem or a bypass that is lost on the way.
        #[test]
        fn a_list_that_crossed_says_what_the_hubs_says(files in files()) {
            saman::entry(|b| {
                let h = Home::new(b);
                let hub = hub_of(b, &h, &files);
                let process = SharedDeny::not_told();
                process.told(hub.crossing()).unwrap();

                assert_eq!(process.state(), hub.state());
                assert_eq!(process.held().vectors().is_some(), hub.held().vectors().is_some());
                assert_eq!(*process.changes().borrow(), *hub.changes().borrow());
                assert_eq!(process.held().search().map_err(drop).err(), hub.held().search().map_err(drop).err());
                for (here, there) in [
                    (process.held().now(), hub.held().now()),
                    (process.held().door(), hub.held().door()),
                    (process.held().after().last_whole(), hub.held().after().last_whole()),
                ] {
                    assert!(here.same(&there), "{here:?} is not {there:?}");
                    assert_eq!(here.bypassed(), there.bypassed());
                    assert_eq!(here.waits(), there.waits());
                    for name in NAMES {
                        let at = h.path(&format!("$HOME/{name}"));
                        assert_eq!(here.check(b, &at), there.check(b, &at), "{name}");
                        assert_eq!(here.check_root(b, &at), there.check_root(b, &at), "{name}");
                        assert_eq!(here.keeps(b, &at), there.keeps(b, &at), "{name}");
                    }
                    assert_eq!(here.check_root(b, &h.home), there.check_root(b, &h.home));
                }
            })
            .unwrap();
        }
    }

    /// A denied folder whose real name is not UTF-8 is denied in the search's process too. Catches: a path that crosses in a
    /// form that names another file.
    #[test]
    fn a_folder_whose_name_is_no_text_stays_denied_in_the_searchs_process() {
        use std::os::unix::ffi::OsStrExt;
        saman::entry(|b| {
            let h = Home::new(b);
            let real = h.home.join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
            eitri::fs::create_dir_all(b, &real).unwrap();
            eitri::replace_file(b, &real.join("x.md"), b"fixture\n").unwrap();
            eitri::fs::symlink(b, &real, h.home.join("cafe")).unwrap();
            h.deny(b, json!([{"kind": "folder", "path": "~/cafe"}]));
            let hub = SharedDeny::new(h.load(b));
            let process = SharedDeny::not_told();
            process.told(hub.crossing()).unwrap();
            let list = process.held().search().unwrap();
            assert!(list.refusal(b, &real.join("x.md")).is_some());
            assert_eq!(list.user_entries(), hub.held().now().user_entries());
        })
        .unwrap();
    }

    /// Each way to take one field out of VALUE, at any depth, by its name.
    fn without_one_field(value: &Value) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        match value {
            Value::Object(fields) => {
                for (name, inner) in fields {
                    let mut less = fields.clone();
                    less.remove(name);
                    out.push((name.clone(), Value::Object(less)));
                    for (at, changed) in without_one_field(inner) {
                        let mut one = fields.clone();
                        one.insert(name.clone(), changed);
                        out.push((format!("{name}.{at}"), Value::Object(one)));
                    }
                }
            }
            Value::Array(items) => {
                for (i, inner) in items.iter().enumerate() {
                    for (at, changed) in without_one_field(inner) {
                        let mut one = items.clone();
                        one[i] = changed;
                        out.push((format!("{i}.{at}"), Value::Array(one)));
                    }
                }
            }
            _ => {}
        }
        out
    }

    /// Catches: a process that works with a part of the list, because a field that is not there is taken for an empty one. The
    /// error shows no path.
    #[test]
    fn a_list_that_is_not_whole_is_refused_and_changes_nothing() {
        saman::entry(|b| {
            let h = Home::new(b);
            let all = Files {
                entries: vec![(0, 0)],
                opt_ins: vec![4],
                problem: 1,
                bypass: true,
            };
            let whole = hub_of(b, &h, &all).crossing();
            let less = without_one_field(&whole);
            for field in ["now.user", "whole", "bypass", "now.fault", "now.broken"] {
                assert!(less.iter().any(|(at, _)| at == field), "{field}");
            }
            for (at, value) in less {
                let process = SharedDeny::not_told();
                let e = process.told(value).expect_err(&at).to_string();
                assert!(!e.contains("x.md") && !e.contains("home"), "{at}: {e}");
                assert_eq!(
                    process.held().search().unwrap_err(),
                    NoList::NotTold,
                    "{at}"
                );
            }
            let mut more = whole;
            more["now"]["another"] = json!(1);
            assert!(SharedDeny::not_told().told(more).is_err(), "a field more");
        })
        .unwrap();
    }

    /// What happens to the deny list of the search's process.
    #[derive(Clone, Copy, Debug)]
    enum Word {
        /// The hub tells list N.
        Told(usize),
        /// The hub tells something that is no list.
        Bad,
        Over,
    }

    proptest! {
        /// Whatever happens to the search's process, only the list that its hub told last opens a door: none before the first
        /// one, none after the link's end. Work that runs on holds to the list that it had, so it takes no row out.
        #[test]
        fn only_the_hubs_last_word_opens_a_door(
            words in proptest::collection::vec(
                prop_oneof![
                    4 => (0..2usize).prop_map(Word::Told),
                    1 => Just(Word::Bad),
                    1 => Just(Word::Over),
                ],
                0..12,
            )
        ) {
            saman::entry(|b| {
                let h = Home::new(b);
                let (x, z) = (h.path("$HOME/a/x.md"), h.path("$HOME/b/z.md"));
                h.file(b, "a/x.md");
                h.file(b, "b/z.md");
                let lists = ["~/a/x.md", "~/b/z.md"].map(|path| {
                    h.deny(b, json!([{"kind": "file", "path": path}]));
                    SharedDeny::new(h.load(b)).crossing()
                });
                let process = SharedDeny::not_told();
                let (mut last, mut over) = (None, false);
                // the work that the first look with a list let begin
                let mut work = None;
                for word in words {
                    match word {
                        Word::Told(n) => {
                            process.told(lists[n].clone()).unwrap();
                            if !over {
                                last = Some(n);
                            }
                        }
                        Word::Bad => assert!(process.told(json!({"now": 1})).is_err()),
                        Word::Over => {
                            process.over();
                            over = true;
                        }
                    }
                    let open = last.filter(|_| !over);
                    let denies = |list: &DenyList| {
                        (list.refusal(b, &x).is_some(), list.refusal(b, &z).is_some())
                    };
                    let of = |n: Option<usize>| n.map_or((true, true), |n| (n == 0, n == 1));
                    assert_eq!(process.held().search().ok().map(|l| denies(&l)), open.map(|n| of(Some(n))));
                    assert_eq!(process.held().vectors().is_some(), open.is_some());
                    assert_eq!(denies(&process.held().now()), of(open));
                    assert_eq!(denies(&process.held().door()), of(open));
                    if work.is_none() && open.is_some() {
                        work = Some(process.held().after());
                    }
                    if let Some(work) = &work {
                        assert_eq!(denies(&work.last_whole()), of(last), "work that runs on");
                    }
                    assert_eq!(process.state() == DenyState::NotTold, open.is_none());
                    assert!(!process.bypass("") && process.held().search().is_ok() == open.is_some());
                }
            })
            .unwrap();
        }
    }

    /// `read` is the only constructor, `load` is the one of the tests, and nothing changes a list: no public field, no
    /// `&mut self` method, no other function that answers a list, no trait that builds one. The list of another process
    /// ([`crossing`]) is made only by [`SharedDeny::told`], which gives none away. And [`SharedDeny`] gives nobody a list: only
    /// the answer of a look does ([`Looked`], and [`After`] for the work that it let begin).
    #[test]
    fn no_api_lifts_it() {
        let src = include_str!("deny/crossing.rs");
        assert!(!src.contains("pub fn") && !src.contains("pub(crate)"));
        let src = include_str!("deny.rs");
        let code = &src[..src.find("#[cfg(test)]").unwrap()];
        let for_tests = "#[cfg(any(test, feature = \"test-hooks\"))]";
        for (file, code) in [
            ("deny.rs", code),
            ("deny/look.rs", include_str!("deny/look.rs")),
        ] {
            for (at, _) in code.match_indices("impl SharedDeny {") {
                let imp = &code[at..at + code[at..].find("\n}\n").unwrap()];
                for (at, _) in imp.match_indices("fn ") {
                    let sig = &imp[at..at + imp[at..].find('{').unwrap()];
                    let gives = sig.split("->").nth(1).unwrap_or_default();
                    assert!(!gives.contains("DenyList"), "{file}: {sig}");
                }
            }
        }
        let loads = code.find("    pub fn load(b").unwrap();
        assert!(code[..loads].trim_end().ends_with(for_tests));
        let start = code.find("pub struct DenyList {").unwrap();
        let body = &code[start + "pub struct DenyList {".len()..];
        let fields = &body[..body.find('}').unwrap()];
        assert!(!fields.contains("pub"), "a public field: {fields}");
        assert!(
            code[..start].trim_end().ends_with("#[derive(Debug)]"),
            "a derive that builds one"
        );
        assert_eq!(code.matches("impl DenyList {").count(), 1);
        assert!(
            !code.contains(&["for", "DenyList"].join(" ")),
            "a trait implemented for it"
        );
        let imp = &code[code.find("impl DenyList {").unwrap()..];
        let imp = &imp[..imp.find("\n}\n").unwrap()];
        let mut constructors = Vec::new();
        for (at, _) in imp.match_indices("pub fn ") {
            let sig = &imp[at..at + imp[at..].find('{').unwrap()];
            assert!(!sig.contains("&mut self"), "a setter: {sig}");
            if sig.contains("-> DenyList") || sig.contains("-> Self") {
                constructors.push(sig.to_string());
            }
        }
        assert_eq!(constructors.len(), 1, "{constructors:?}");
        assert!(constructors[0].starts_with("pub fn load("));
        for (at, _) in code.match_indices("pub fn ") {
            let sig = &code[at..at + code[at..].find('{').unwrap()];
            if !sig.starts_with("pub fn load(") {
                assert!(!sig.contains("-> DenyList"), "another constructor: {sig}");
            }
        }
    }

    /// Claude Code's sessions folder under a home.
    const CLAUDE_PROJECTS: &str = ".claude/projects";

    #[test]
    fn the_clis_past_sessions_are_never_reached() {
        saman::entry(|b| {
            let h = Home::new(b);
            let claude = format!("{CLAUDE_PROJECTS}/-w/a1.jsonl");
            h.file(b, &claude);
            h.file(b, ".codex/sessions/2026/11/03/rollout-x.jsonl");
            h.file(b, ".gemini/tmp/ab12/chats/session-x.jsonl");
            h.file(b, ".claude/settings.json");
            let list = h.load(b);
            for p in [
                claude.as_str(),
                ".codex/sessions/2026/11/03/rollout-x.jsonl",
                ".gemini/tmp/ab12/chats/session-x.jsonl",
            ] {
                assert!(
                    matches!(
                        list.check(b, &h.home.join(p)),
                        Verdict::Denied {
                            tier: Tier::Hard,
                            ..
                        }
                    ),
                    "{p}"
                );
            }
            assert_eq!(
                list.check(b, &h.home.join(".claude/settings.json")),
                Verdict::Allowed
            );
            match list.check_root(b, &h.home) {
                RootVerdict::Contains { denied } => {
                    for p in [".claude/projects", ".codex/sessions", ".gemini/tmp"] {
                        assert!(
                            denied.contains(&eitri::fs::canonicalize(b, h.home.join(p)).unwrap()),
                            "{p}: {denied:?}"
                        );
                    }
                }
                other => panic!("{other:?}"),
            }
        })
        .unwrap();
    }
}
