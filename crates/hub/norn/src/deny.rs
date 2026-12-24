//! The personal-notes deny-list (Task 9; storage §5.6, calls 8 and 19): everything under `HOME/org/` except
//! `HOME/org/board.org`, compared after `canonicalize`. A hard tier no opt-in lifts; a soft tier the user's per-file
//! opt-ins (`<config>/personal-notes-allow.json`) lift. The user adds files, folders and globs to the hard tier in
//! `<config>/personal-notes-deny.json` (question 5). Every door checks every path a record carries ([`paths_of`],
//! [`DenyList::check_record`]). `load` is the only constructor, and nothing sets a list's contents.
//!
//! Pure Rust over `std::fs` (no `/proc`): the same on Linux, macOS and Android.

use std::borrow::Cow;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use sha1::{Digest, Sha1};
use tokio::sync::watch;

use crate::hidden;

/// The hub's current list, the one that every door of the hub reads: replaced whole by a reload (Task 9b), read as a
/// snapshot, and a change of it is an event ([`SharedDeny::changes`]). Whoever keeps a snapshot works by an old list from
/// the next [`SharedDeny::set`] on. The search asks for a list that says all that the user keeps out
/// ([`SharedDeny::search`]); the work graph takes the list as it is ([`SharedDeny::now`]).
#[derive(Clone, Debug)]
pub struct SharedDeny(Arc<watch::Sender<InForce>>);

/// What [`SharedDeny`] holds.
#[derive(Clone, Debug)]
pub struct InForce {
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

    fn search(&self) -> Result<Arc<DenyList>, Broken> {
        match (&self.now.broken, &self.bypass) {
            (None, _) => Ok(self.now.clone()),
            (Some(_), Some(list)) => Ok(list.clone()),
            (Some(broken), None) => Err(broken.clone()),
        }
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
    pub fn new(list: impl Into<Arc<DenyList>>) -> SharedDeny {
        SharedDeny(Arc::new(watch::Sender::new(InForce::of(list.into()))))
    }

    /// The list of HOME and CONFIG_DIR as it is now ([`DenyList::load`]), shared from here on.
    pub fn load(b: &saman::Blocking, home: &Path, config_dir: &Path) -> SharedDeny {
        SharedDeny::new(DenyList::load(b, home, config_dir))
    }

    /// The list in force, as much of it as could be read ([`DenyList::load`]).
    pub fn now(&self) -> Arc<DenyList> {
        self.0.borrow().now.clone()
    }

    /// The list in force, for a door that must know all that the user keeps out: an error while the user's file has a
    /// problem that the user does not bypass. Two reads give the same `Arc` when no list came between them.
    pub fn search(&self) -> Result<Arc<DenyList>, Broken> {
        self.0.borrow().search()
    }

    /// The list for a door of the work graph: what comes in with a path, and what leaves. While the user's file has a
    /// problem that the user does not bypass, it denies every path ([`DenyList::closed`]). A record with no path goes on.
    pub fn door(&self) -> Arc<DenyList> {
        let held = self.0.borrow();
        held.search().unwrap_or_else(|broken| {
            Arc::new(DenyList {
                closed: true,
                ..held.now.with(broken)
            })
        })
    }

    /// The list that a text may get a vector under: the one in force, when it says all that the user keeps out. None while
    /// the user's file has a problem, bypassed or not: a text that is sent to a provider cannot be taken back.
    pub fn vectors(&self) -> Option<Arc<DenyList>> {
        let held = self.0.borrow();
        held.now.broken.is_none().then(|| held.now.clone())
    }

    /// The list for work that runs on while the user's file has a problem, until it is stopped: the last whole one.
    pub fn last_whole(&self) -> Arc<DenyList> {
        let held = self.0.borrow();
        let whole = || held.whole.as_ref().unwrap_or(&held.now).clone();
        held.search().unwrap_or_else(|_| whole())
    }

    pub fn state(&self) -> DenyState {
        self.0.borrow().state()
    }

    /// The search goes on past the problem that has MARK, until the file is another one, [`SharedDeny::end_bypass`], or a
    /// restart of the hub. Only for the user's own word. False, and nothing changes, when the file has another problem now or
    /// none: the user has not seen that one.
    pub fn bypass(&self, mark: &str) -> bool {
        let mut done = false;
        self.0.send_if_modified(|held| {
            let seen = held.now.broken.as_ref().is_some_and(|b| b.mark == mark);
            done = seen;
            seen && held.bypass.is_none() && held.go_past()
        });
        done
    }

    /// The search is stopped again, when the user bypassed a problem.
    pub fn end_bypass(&self) {
        self.0.send_if_modified(|held| held.bypass.take().is_some());
    }

    /// LIST is in force from now on, and every follower hears of it; a list that says the same as the one in force
    /// changes nothing. A list whose file went away since the last one is [`Broken`] ([`InForce::gone`]).
    pub fn set(&self, mut list: Arc<DenyList>) {
        self.0.send_if_modified(|held| {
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

    /// Changes each time another list comes in force.
    pub fn changes(&self) -> watch::Receiver<InForce> {
        self.0.subscribe()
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
    /// Every path is denied: the list of a door while `broken` stands ([`SharedDeny::door`]).
    closed: bool,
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
    ///   ([`SharedDeny::set`]).
    /// - The opt-in file: unreadable, malformed or group/other-writable means none, with a warning; an entry that is
    ///   not an existing regular file under the denied root is ignored, with a warning; an entry in the hard tier is
    ///   kept (it opens nothing) with a warning.
    /// - The deny file: unreadable or malformed means the built-ins only; group/other-writable still applies its
    ///   entries; a bad entry is ignored. Each of these warns and also drops every opt-in (fail closed: what the user
    ///   meant to keep out is not known). A file or an entry that cannot be read makes the list [`Broken`] too, which
    ///   stops the search ([`SharedDeny::search`]).
    pub fn load(b: &saman::Blocking, home: &Path, config_dir: &Path) -> DenyList {
        let literal = home.join("org");
        let org = resolve(b, &literal).unwrap_or(literal);
        let mut list = DenyList {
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
        if list.load_user_entries(b, home, config_dir) {
            if eitri::fs::present(b, config_dir.join(ALLOW_FILE)) {
                list.warnings.push(format!(
                    "{ALLOW_FILE}: not applied while {DENY_FILE} has problems; no file is opened"
                ));
            }
        } else {
            list.load_opt_ins(b, home, config_dir);
        }
        list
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

    /// Why this list denies every path, in words for the user that name no path: only the list of [`SharedDeny::door`]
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
    pub fn absent(&self) -> &[PathBuf] {
        &self.absent
    }

    /// PATH's verdict, resolved first (`..`, `//`, links); the hard tier before the opt-ins. PATH is denied when its
    /// resolved form is, and also when the name it was given by is (a link in `~/org` to a file elsewhere). A hidden file
    /// of a mirror ([`crate::hidden`]) has the text of its file, so it is denied when its file is. A relative path is
    /// denied.
    pub fn check(&self, b: &saman::Blocking, path: &Path) -> Verdict {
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
            others.extend(hidden::file_of(at).map(|file| self.check(b, &file)));
        }
        for v in others {
            if strictness(&v) > strictness(&worst) {
                worst = v;
            }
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

    /// This list with the problem BROKEN.
    fn with(&self, broken: Broken) -> DenyList {
        DenyList {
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

    /// Why PATH is denied; none when it is not (allowed, the board, or opted in).
    pub fn refusal(&self, b: &saman::Blocking, path: &Path) -> Option<String> {
        match self.check(b, path) {
            Verdict::Denied { why, .. } => Some(why),
            Verdict::Allowed | Verdict::Board | Verdict::OptedIn => None,
        }
    }

    /// Whether this list may deny a path under ROOT, canonical: false only when none can be. Links are not followed: for a
    /// reader that never reads through one. An entry for a file reaches the hidden files of its mirror ([`crate::hidden`]).
    pub fn reaches(&self, root: &Path) -> bool {
        overlap(&self.org, root)
            || self.sessions.iter().any(|s| overlap(s, root))
            || self.user.iter().any(|e| overlap(e.zone(), root))
            || hidden::file_of(root).is_some_and(|file| self.reaches(&file))
    }

    /// Whether OLD and this list may differ about being [`Verdict::Allowed`] for a path under ROOT, canonical. The opt-ins
    /// do not count: a file that needs one is not `Allowed` with it either. A bypass that began or ended counts everywhere:
    /// it holds more than files (no new vectors).
    pub fn moved_under(&self, old: &DenyList, root: &Path) -> bool {
        let only_in = |a: &DenyList, b: &DenyList| {
            a.user
                .iter()
                .any(|e| !b.user.contains(e) && overlap(e.zone(), root))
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

    /// Reads DENY_FILE; true when it has a problem (opt-ins are then dropped).
    fn load_user_entries(&mut self, b: &saman::Blocking, home: &Path, config_dir: &Path) -> bool {
        let (json, as_read, loose) = match read_json(b, &config_dir.join(DENY_FILE)) {
            Config::Missing => {
                self.missing = true;
                return false;
            }
            Config::Bad { why, as_read } => {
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

    /// Reads ALLOW_FILE (after the user entries, so a hard-tier opt-in is seen as one).
    fn load_opt_ins(&mut self, b: &saman::Blocking, home: &Path, config_dir: &Path) {
        let read = match read_json(b, &config_dir.join(ALLOW_FILE)) {
            Config::Missing => return,
            Config::Bad { why, .. } => Err(format!("{ALLOW_FILE}: {why}")),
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

/// macOS volumes fold case by default (`cfg(target_os = "macos")`); Linux and Android compare bytes.
#[cfg(target_os = "macos")]
fn fold(path: &Path) -> Cow<'_, Path> {
    Cow::Owned(PathBuf::from(path.to_string_lossy().to_lowercase()))
}

/// macOS volumes fold case by default (`cfg(target_os = "macos")`); Linux and Android compare bytes.
#[cfg(not(target_os = "macos"))]
fn fold(path: &Path) -> Cow<'_, Path> {
    Cow::Borrowed(path)
}

/// PATH with every link resolved (`std::fs::canonicalize`). For a path that does not exist, the nearest existing
/// parent is canonicalized and the rest appended, a dangling link followed to its target. `None` for a link loop.
fn resolve(b: &saman::Blocking, path: &Path) -> Option<PathBuf> {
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
                        Err(_) => next,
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
    let warning = match (kind, eitri::fs::metadata(b, &real)) {
        (EntryKind::File, Ok(meta)) if meta.is_dir() => {
            Some(format!("{raw}: a folder, listed as a file"))
        }
        (EntryKind::Folder, Ok(meta)) if !meta.is_dir() => Some(format!("{raw}: not a folder")),
        _ => None,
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
    /// AS_READ: what the file is with this problem ([`Broken::mark`]).
    Bad {
        why: String,
        as_read: Vec<u8>,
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
    let unread = |why: String| Config::Bad {
        why,
        as_read: format!("{:?}", crate::privacy::stamp(b, path)).into_bytes(),
    };
    let failed = |e: std::io::Error| unread(format!("cannot be read ({e})"));
    // Checked before opening, so a FIFO in its place never blocks the hub.
    match eitri::fs::metadata(b, path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Config::Missing,
        Err(e) => return failed(e),
        Ok(meta) if !meta.is_file() => return unread("not a regular file".into()),
        Ok(_) => {}
    }
    let file = match eitri::fs::open(b, path) {
        Ok(file) => file,
        Err(e) => return failed(e),
    };
    let meta = match file.metadata() {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return unread("not a regular file".into()),
        Err(e) => return failed(e),
    };
    let mut as_read = Vec::new();
    if let Err(e) = file.take(MAX_FILE + 1).read_to_end(&mut as_read) {
        return failed(e);
    }
    if as_read.len() as u64 > MAX_FILE {
        return unread("larger than 1 MiB".into());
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

    use serde_json::json;

    use super::*;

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
            assert!(!none.reaches(&a) && none.reaches(&h.path("$HOME")));
            for entry in [
                json!([{"kind": "file", "path": "~/a/den/x.md"}]),
                json!([{"kind": "folder", "path": "~/a/den"}]),
                json!([{"kind": "folder", "path": "~/a"}]),
                json!([{"kind": "glob", "path": "~/a/den/x*"}]),
            ] {
                h.deny(b, entry.clone());
                let list = h.load(b);
                assert!(list.reaches(&a), "{entry}");
                assert!(!list.reaches(&other), "{entry}");
                assert!(list.moved_under(&none, &a), "added: {entry}");
                assert!(none.moved_under(&list, &a), "taken away: {entry}");
                assert!(!list.moved_under(&none, &other), "{entry}");
                assert!(!list.moved_under(&h.load(b), &a), "the same: {entry}");
            }
            h.deny(b, json!([]));
            h.allow(b, &["$HOME/org/reading.org"]);
            assert!(!h.load(b).moved_under(&none, &h.path("$HOME")));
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
            assert!(list.reaches(&h.path("$HOME/a/.x.md.mirror-swap")));
            assert!(list.reaches(&h.path("$HOME/a/.x.md.mirror-save-1")));
            assert!(!list.reaches(&h.path("$HOME/a/.z.md.mirror-swap")));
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
            let (first, changes) = (shared.now(), shared.changes());
            shared.set(Arc::new(h.load(b)));
            assert!(!changes.has_changed().unwrap());
            assert!(Arc::ptr_eq(&first, &shared.now()));

            h.deny(b, json!([{"kind": "file", "path": "~/a/x.md"}]));
            shared.set(Arc::new(h.load(b)));
            assert!(changes.has_changed().unwrap());
            assert!(shared.now().refusal(b, &h.path("$HOME/a/x.md")).is_some());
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
            assert!(shared.search().is_ok(), "no file");
            let entry = json!({"kind": "file", "path": "~/a/x.md"});
            h.deny(b, json!([entry, {"kind": "file", "path": "~/gone/y.md"}]));
            shared.set(Arc::new(h.load(b)));
            let whole = shared.search().unwrap();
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
                let e = shared.search().unwrap_err().to_string();
                assert!(e.starts_with(DENY_FILE) && e.contains(says), "{e}");
                assert!(!e.contains("x.md"), "{e}");
                assert!(Arc::ptr_eq(&shared.last_whole(), &whole), "{text}");
            }

            let text = json!({"version": 1, "entries": [entry]}).to_string();
            h.config_file(b, DENY_FILE, &text, 0o666);
            shared.set(Arc::new(h.load(b)));
            assert!(shared.search().unwrap().refusal(b, &named).is_some());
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
            assert!(shared.search().is_ok(), "it kept nothing out");

            h.deny(b, json!([{"kind": "file", "path": "~/a/x.md"}]));
            shared.set(Arc::new(h.load(b)));
            away(&shared);
            let gone = shared.search().unwrap_err();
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
            assert_eq!(shared.search().unwrap_err(), gone);

            // the bypass holds to the list that went
            assert!(shared.bypass(gone.mark()));
            let list = shared.search().unwrap();
            assert_eq!(list.bypassed().unwrap().1, Holds::LastWhole);
            assert!(list.refusal(b, &named).is_some());

            h.deny(b, json!([]));
            shared.set(Arc::new(h.load(b)));
            assert_eq!(shared.state(), DenyState::InForce);
            assert!(shared.search().unwrap().refusal(b, &named).is_none());

            // a file with a problem goes: what it kept out is not known either
            h.config_file(b, DENY_FILE, "{", 0o600);
            shared.set(Arc::new(h.load(b)));
            away(&shared);
            let e = shared.search().unwrap_err().to_string();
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
                let list = shared.door();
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
                let said = shared.door().refusal(b, &y).unwrap();
                assert!(said.starts_with(DENY_FILE), "{said}");
                assert!(!said.contains("y.md") && !said.contains("x.md"), "{said}");

                assert!(shared.bypass(shared.search().unwrap_err().mark()));
                let list = shared.door();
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
                shared.search().unwrap_err().mark().to_string()
            };

            // no list without a problem yet: the built-ins
            let shared = SharedDeny::new(h.load(b));
            h.config_file(b, DENY_FILE, "{", 0o600);
            let none = SharedDeny::new(h.load(b));
            assert!(none.bypass(none.search().unwrap_err().mark()));
            let list = none.search().unwrap();
            assert_eq!(list.bypassed().unwrap().1, Holds::BuiltIns);
            assert!(!denies(&list, "a/x.md") && denies(&list, "org/notes.org"));

            h.deny(b, json!([entry("x.md")]));
            shared.set(Arc::new(h.load(b)));
            assert!(!denies(&shared.search().unwrap(), "org/reading.org"));

            // the file cannot be parsed: the last whole list, less the opt-ins
            let first = broken(&shared, "{");
            let changes = shared.changes();
            assert!(!shared.bypass("another") && !changes.has_changed().unwrap());
            assert!(shared.bypass(&first) && changes.has_changed().unwrap());
            let list = shared.search().unwrap();
            assert_eq!(list.bypassed().unwrap().1, Holds::LastWhole);
            assert!(denies(&list, "a/x.md") && denies(&list, "org/reading.org"));
            assert!(list.moved_under(&shared.now(), &h.path("$HOME/a")));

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
            let list = shared.search().unwrap();
            assert!(denies(&list, "a/x.md") && !denies(&list, "a/y.md"));
            assert!(Arc::ptr_eq(&shared.last_whole(), &list));
            shared.end_bypass();
            assert!(shared.search().is_err());

            // the file is right: no bypass is left, and none can start
            assert!(shared.bypass(&second));
            h.deny(b, json!([entry("x.md"), entry("y.md")]));
            shared.set(Arc::new(h.load(b)));
            assert_eq!(shared.state(), DenyState::InForce);
            assert!(denies(&shared.search().unwrap(), "a/y.md"));
            assert!(!shared.bypass(&second));
        })
        .unwrap();
    }

    /// `load` is the only constructor and nothing changes a list: no public field, no `&mut self` method, no other
    /// function that answers a list, no trait that builds one.
    #[test]
    fn no_api_lifts_it() {
        let src = include_str!("deny.rs");
        let code = &src[..src.find("#[cfg(test)]").unwrap()];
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
