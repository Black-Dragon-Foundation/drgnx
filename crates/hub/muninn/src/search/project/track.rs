//! The record of each tree (the main checkout and each open worktree): whether its watch runs, how old the last listing is
//! that covers it, and which events are written. It is the one part of the project that says that a tree is **current**
//! ([`Tracks::lacks`] nothing); each part that needs to know asks it.
//!
//! - **One count.** Each event, each doubt and each listing takes the next number of one count, so any two of them compare,
//!   also of two trees. No clock decides an order.
//! - **An event** of a tree raises `seen` in the lock that puts it in the queue. A step that has written what it took raises
//!   `taken`. For a worktree the step only starts a job: the number is owed until that job ends well.
//! - **A doubt** is a time when events can have been missed: the project opened, a watch joined, the queue ran over, a watch
//!   was lost, the rules that say which files count moved, a job failed, a query got no proof. Only a listing that began
//!   after it ends it.
//! - **A listing** has the number that was taken before it began ([`Ticket`]). It covers every event and every doubt with a
//!   smaller number.
//! - **A query** takes what it needs as a value ([`Need`]): the last doubt and the last event at the time of its proof. What
//!   comes later is the next query's, so queries do not take each other's answer away.
//! - **The files that lack** ([`Tracks::lacks`]) are named as long as only files changed since the rows were current: a query
//!   that does not wait for the step answers and says which files are not up to date.
//! - **A late proof** (`late`): the watcher did not tell of a query's cookie in time. The queries that come next do not wait
//!   for another one; each lists the tree, as with no watcher. The cookie's event, when it comes after all, or a new join
//!   ends that.
//!
//! The record is memory only. After a restart each tree has a doubt (`Opened`), so nothing is current before a listing.
//! [`Track::apply`] is the one writer of a record; only [`Tracks`] calls it, in one short lock that no wait is under.

use super::events;
use hrafn::{MAIN_TREE, SeedWhy, TreeStage, WatchEvent};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

/// Why a tree's rows may be behind its checkout: events can have been missed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doubt {
    /// The project opened: nobody watched before.
    Opened,
    /// The tree joined the watch: nobody watched before.
    Joined,
    /// The kernel's queue or the project's ran over.
    Overflow,
    /// The watcher lost the tree's watches.
    Lost,
    /// The rules that say which files count moved (`.gitignore`, `.gitattributes`, git's `config` and `info/exclude`, the
    /// repository's `.drgnx/search.toml`).
    Rules,
    /// A seed, a check or a re-check of the tree ended with an error.
    JobFailed,
    /// A query got no proof that every event has come.
    NoProof,
}

impl Doubt {
    pub fn as_str(self) -> &'static str {
        match self {
            Doubt::Opened => "opened",
            Doubt::Joined => "joined",
            Doubt::Overflow => "overflow",
            Doubt::Lost => "lost",
            Doubt::Rules => "rules",
            Doubt::JobFailed => "job-failed",
            Doubt::NoProof => "no-proof",
        }
    }
}

/// Why no watcher serves a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnwatchedWhy {
    /// The watch budget is spent and this was the least recently used tree.
    Evicted,
    /// The watcher does not watch it (none runs, or it refused the tree).
    NotWatched,
    /// The watcher lost the tree's watches ([`WatchEvent::Lost`]). The next use of the tree asks for its watch again.
    Lost,
}

impl UnwatchedWhy {
    pub fn as_str(self) -> &'static str {
        match self {
            UnwatchedWhy::Evicted => "evicted",
            UnwatchedWhy::NotWatched => "not-watched",
            UnwatchedWhy::Lost => "lost",
        }
    }
}

/// A worktree's state as the project shows it: the stage that the store keeps, and what the record says of its watch and
/// its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeState {
    /// Its first rows are being made: the base answers.
    Seeding(SeedWhy),
    /// Watched, and its rows are of a listing that is newer than each doubt.
    Live,
    /// Its rows may be behind the checkout: the next query checks it.
    Stale(Doubt),
    /// No watcher serves it: each query checks it.
    Unwatched(UnwatchedWhy),
}

impl TreeState {
    /// The state's name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            TreeState::Seeding(_) => "seeding",
            TreeState::Live => "live",
            TreeState::Stale(_) => "stale",
            TreeState::Unwatched(_) => "unwatched",
        }
    }

    /// The reason's name; none for `Live`.
    pub fn why(self) -> Option<&'static str> {
        match self {
            TreeState::Live => None,
            TreeState::Seeding(why) => Some(why.as_str()),
            TreeState::Stale(why) => Some(why.as_str()),
            TreeState::Unwatched(why) => Some(why.as_str()),
        }
    }

    /// Whether the tree is seeding.
    pub fn seeding(self) -> bool {
        matches!(self, TreeState::Seeding(_))
    }
}

/// The watch of a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Watch {
    /// No watch, and why. AGAIN: the tree's next use asks for one.
    Off {
        why: UnwatchedWhy,
        again: bool,
    },
    /// A query asked for the watch and waits for it. LOST: the tree had one before and lost it.
    Joining {
        lost: bool,
    },
    On,
}

/// How far the rows cover the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cover {
    /// Events can have been missed up to the number SINCE. The last listing that is in the rows began at LISTED.
    Unknown { why: Doubt, since: u64, listed: u64 },
    /// The last listing in the rows began at LISTED, after each doubt.
    Listed { listed: u64 },
}

/// What a query needs of a tree: a listing that is newer than SINCE, and each event up to SEEN in the rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Need {
    since: u64,
    seen: u64,
}

/// What a listing is a listing of. It is read before the listing begins, and the two go together from then on: what
/// happened later can be missing in the files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ticket {
    /// The listing's number in the count of the records.
    pub at: u64,
    /// The newest edit stamp of the store ([`hrafn::state::ticket`]): the marks up to it are the pass's to take away.
    pub stamp: i64,
    /// The newest save: a row that a later save wrote is not the pass's.
    pub mark: u64,
}

/// What changes a record. AT is the event's number in the count.
#[derive(Clone, Debug)]
enum Event {
    /// The watcher told of a change: of FILE, or of something else than one file.
    Told {
        at: u64,
        file: Option<String>,
    },
    /// A step has written what it took at AT.
    Took {
        at: u64,
    },
    /// The step at AT left work to a job of the tree.
    Owes {
        at: u64,
    },
    /// The job for the step at AT ended well.
    Paid {
        at: u64,
    },
    /// A listing that began at AT is in the rows.
    Listed {
        at: u64,
    },
    /// A query asks for the watch.
    Joins,
    /// The watch runs, from before AT.
    Joined {
        at: u64,
    },
    /// The watcher refused the tree.
    Refused,
    /// The query that asked for the watch went away before the answer.
    JoinCut,
    /// The tree gave its watch up for another one.
    Evicted,
    /// The watcher lost the tree.
    Lost {
        at: u64,
    },
    Doubt {
        why: Doubt,
        at: u64,
    },
    /// The event of a query's proof did not come in time.
    ProofLate,
    /// The event of a proof came.
    ProofCame,
}

/// The record of one tree.
#[derive(Clone, Debug)]
struct Track {
    watch: Watch,
    cover: Cover,
    /// The last event that the watcher told of.
    seen: u64,
    /// The last step whose write is in the store.
    taken: u64,
    /// The steps whose job has not ended well, each with the step that was written before it.
    owed: BTreeMap<u64, u64>,
    /// The event of a proof did not come: no query asks for another one until that event comes or the tree joins the watch
    /// again. Each query checks the tree itself meanwhile.
    late: bool,
    /// The files whose event is not in the rows yet, each with its last event: what an answer names. At most
    /// [`NAMED_FILES`]; one more is an event without a name.
    files: BTreeMap<String, u64>,
    /// The last event that names no file.
    unnamed: u64,
}

/// How many files of events that are not in the rows a record names.
const NAMED_FILES: usize = 64;

impl Track {
    /// A tree that opens now, at AT.
    fn opened(at: u64) -> Track {
        Track {
            watch: Watch::Off {
                why: UnwatchedWhy::NotWatched,
                again: true,
            },
            cover: Cover::Unknown {
                why: Doubt::Opened,
                since: at,
                listed: 0,
            },
            seen: 0,
            taken: 0,
            owed: BTreeMap::new(),
            late: false,
            files: BTreeMap::new(),
            unnamed: 0,
        }
    }

    /// The last number up to which each event is in the rows, by a listing or by the steps.
    fn covered(&self) -> u64 {
        self.listed().max(self.written())
    }

    fn listed(&self) -> u64 {
        match self.cover {
            Cover::Unknown { listed, .. } | Cover::Listed { listed } => listed,
        }
    }

    /// The last number whose event is in the rows, by the steps and their jobs alone.
    fn written(&self) -> u64 {
        self.owed
            .first_key_value()
            .map_or(self.taken, |(_, before)| *before)
    }

    /// The one writer of a record.
    fn apply(&mut self, ev: Event) {
        match ev {
            Event::Told { at, file } => {
                self.seen = at;
                match file {
                    Some(file)
                        if self.files.len() < NAMED_FILES || self.files.contains_key(&file) =>
                    {
                        self.files.insert(file, at);
                    }
                    _ => self.unnamed = at,
                }
            }
            Event::Took { at } => self.taken = self.taken.max(at),
            Event::Owes { at } => {
                self.owed.insert(at, self.taken);
            }
            Event::Paid { at } => {
                self.owed.remove(&at);
            }
            Event::Listed { at } => {
                let listed = self.listed().max(at);
                self.owed.retain(|step, _| *step > listed);
                self.cover = match self.cover {
                    Cover::Unknown { why, since, .. } if since > listed => {
                        Cover::Unknown { why, since, listed }
                    }
                    _ => Cover::Listed { listed },
                };
            }
            Event::Joins => {
                if let Watch::Off { why, .. } = self.watch {
                    self.watch = Watch::Joining {
                        lost: why == UnwatchedWhy::Lost,
                    };
                }
            }
            // a loss that came before this answer took the watch away: the tree is off, and stays it
            Event::Joined { at } => {
                if matches!(self.watch, Watch::Joining { .. }) {
                    self.watch = Watch::On;
                    self.late = false;
                    self.doubt(Doubt::Joined, at);
                }
            }
            Event::Refused => self.unjoin(false),
            Event::JoinCut => self.unjoin(true),
            Event::Evicted => {
                self.watch = Watch::Off {
                    why: UnwatchedWhy::Evicted,
                    again: false,
                };
            }
            Event::Lost { at } => {
                self.watch = Watch::Off {
                    why: UnwatchedWhy::Lost,
                    again: true,
                };
                self.doubt(Doubt::Lost, at);
            }
            Event::Doubt { why, at } => self.doubt(why, at),
            Event::ProofLate => self.late = true,
            Event::ProofCame => self.late = false,
        }
        let covered = self.covered();
        self.files.retain(|_, at| *at > covered);
    }

    /// The join ended with no watch. AGAIN: the next use asks once more.
    fn unjoin(&mut self, again: bool) {
        if let Watch::Joining { lost } = self.watch {
            let why = if lost {
                UnwatchedWhy::Lost
            } else {
                UnwatchedWhy::NotWatched
            };
            self.watch = Watch::Off { why, again };
        }
    }

    /// Events can have been missed up to AT. A query with no proof hides no earlier reason: that one says more.
    fn doubt(&mut self, why: Doubt, at: u64) {
        let why = match self.cover {
            Cover::Unknown { why: was, .. } if why == Doubt::NoProof => was,
            _ => why,
        };
        self.cover = Cover::Unknown {
            why,
            since: at,
            listed: self.listed(),
        };
    }

    fn need(&self) -> Need {
        Need {
            since: match self.cover {
                Cover::Unknown { since, .. } => since,
                Cover::Listed { listed } => listed,
            },
            seen: self.seen,
        }
    }

    fn current(&self, need: Need) -> bool {
        let listed = self.listed();
        listed >= need.since && (listed >= need.seen || self.written() >= need.seen)
    }

    /// What the rows lack of NEED.
    fn lacks(&self, need: Need) -> Lacks {
        if self.current(need) {
            return Lacks::Nothing;
        }
        if self.listed() < need.since || self.unnamed > self.covered() || self.files.is_empty() {
            return Lacks::Unknown;
        }
        Lacks::Files(self.files.keys().cloned().collect())
    }
}

/// What the rows of a tree lack of a query's need ([`Tracks::lacks`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Lacks {
    Nothing,
    /// Only the last changes of these files.
    Files(Vec<String>),
    /// Not known: only a listing says it.
    Unknown,
}

/// What a step takes from the queue.
#[derive(Debug, Default)]
pub(super) struct Batch {
    pub events: Vec<WatchEvent>,
    /// The trees that the watcher lost.
    pub lost: BTreeSet<String>,
    /// The trees whose rules moved.
    pub rules: BTreeSet<String>,
    /// The main checkout joined the watch.
    pub joined: bool,
    /// The step's number: it took every event with a smaller one.
    pub at: u64,
}

struct State {
    /// The last number given.
    count: u64,
    tracks: HashMap<String, Track>,
    /// The watcher's events that no step took yet, bounded ([`events::push_event`]).
    queue: Vec<WatchEvent>,
    /// The parts of the next [`Batch`] that a queue that ran over does not lose.
    lost: BTreeSet<String>,
    rules: BTreeSet<String>,
    joined: bool,
}

impl State {
    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    fn apply(&mut self, key: &str, ev: Event) {
        if let Some(t) = self.tracks.get_mut(key) {
            t.apply(ev);
        }
    }

    fn doubt_all(&mut self, why: Doubt) {
        let at = self.next();
        for t in self.tracks.values_mut() {
            t.apply(Event::Doubt { why, at });
        }
    }
}

/// The records of a project's trees, with the queue of the watcher's events (an event and its number are one change).
pub(super) struct Tracks(Mutex<State>);

impl Tracks {
    /// The records of a project that opens: the main checkout's.
    pub fn new() -> Tracks {
        let mut s = State {
            count: 0,
            tracks: HashMap::new(),
            queue: Vec::new(),
            lost: BTreeSet::new(),
            rules: BTreeSet::new(),
            joined: false,
        };
        let at = s.next();
        s.tracks.insert(MAIN_TREE.into(), Track::opened(at));
        Tracks(Mutex::new(s))
    }

    /// The worktree KEY is open: it has a record from now on (it keeps the one that it has).
    pub fn open(&self, key: &str) {
        let mut s = saman::lock(&self.0);
        if !s.tracks.contains_key(key) {
            let at = s.next();
            s.tracks.insert(key.into(), Track::opened(at));
        }
    }

    /// The worktree KEY is dropped.
    pub fn close(&self, key: &str) {
        saman::lock(&self.0).tracks.remove(key);
    }

    /// The watcher's event EV comes in.
    pub fn push(&self, ev: WatchEvent) {
        let mut s = saman::lock(&self.0);
        match &ev {
            WatchEvent::File { tree, rel } => {
                let at = s.next();
                let file = Some(rel.clone());
                s.apply(tree, Event::Told { at, file });
                if hrafn::save::moves_every_answer(rel) {
                    s.rules.insert(tree.clone());
                    if tree == MAIN_TREE && rel == hrafn::files::REPO_FILE {
                        // the main checkout's file is the rule of each worktree too
                        s.doubt_all(Doubt::Rules);
                    } else {
                        let at = s.next();
                        let why = Doubt::Rules;
                        s.apply(tree, Event::Doubt { why, at });
                    }
                }
            }
            WatchEvent::FolderGone { tree, .. } | WatchEvent::Git { tree } => {
                let at = s.next();
                s.apply(tree, Event::Told { at, file: None });
            }
            WatchEvent::Rules { tree } => {
                s.rules.insert(tree.clone());
                let at = s.next();
                let why = Doubt::Rules;
                s.apply(tree, Event::Doubt { why, at });
                // the set has it: the queue needs no copy
                return;
            }
            WatchEvent::Lost { tree, .. } => {
                let at = s.next();
                s.apply(tree, Event::Lost { at });
                if tree == MAIN_TREE {
                    // the events of the main checkout's folder are those of the refs too
                    s.doubt_all(Doubt::Lost);
                }
                s.lost.insert(tree.clone());
                return;
            }
            WatchEvent::Overflow => s.doubt_all(Doubt::Overflow),
            WatchEvent::Lock { .. } | WatchEvent::Ref { .. } | WatchEvent::Cookie { .. } => {}
        }
        if events::push_event(&mut s.queue, ev) {
            s.doubt_all(Doubt::Overflow);
        }
    }

    /// Everything that came since the last take, with the number of this one.
    pub fn take(&self) -> Batch {
        let mut s = saman::lock(&self.0);
        Batch {
            at: s.next(),
            events: std::mem::take(&mut s.queue),
            lost: std::mem::take(&mut s.lost),
            rules: std::mem::take(&mut s.rules),
            joined: std::mem::take(&mut s.joined),
        }
    }

    /// What the step at AT took is written, or a job owes it ([`Tracks::owes`], called first).
    pub fn took(&self, at: u64) {
        let mut s = saman::lock(&self.0);
        for t in s.tracks.values_mut() {
            t.apply(Event::Took { at });
        }
    }

    /// A job of the tree KEY has to write what the step at AT took.
    pub fn owes(&self, key: &str, at: u64) {
        saman::lock(&self.0).apply(key, Event::Owes { at });
    }

    /// The job of the tree KEY for the step at AT ended well.
    pub fn paid(&self, key: &str, at: u64) {
        saman::lock(&self.0).apply(key, Event::Paid { at });
    }

    /// The number of a listing that begins after this call.
    pub fn ticket(&self) -> u64 {
        saman::lock(&self.0).next()
    }

    /// The listing of the tree KEY that began at AT is in its rows.
    pub fn listed(&self, key: &str, at: u64) {
        saman::lock(&self.0).apply(key, Event::Listed { at });
    }

    /// The number of the last listing that is in the rows of the tree KEY.
    pub fn last_listing(&self, key: &str) -> u64 {
        saman::lock(&self.0)
            .tracks
            .get(key)
            .map_or(0, Track::listed)
    }

    /// Events of the tree KEY can have been missed.
    pub fn doubt(&self, key: &str, why: Doubt) {
        let mut s = saman::lock(&self.0);
        let at = s.next();
        s.apply(key, Event::Doubt { why, at });
    }

    /// What a query needs of the tree KEY now. PROVED: the watcher has proved that every event up to now is in the queue. A
    /// proof of a tree that is not watched is none, and with no proof only a listing from now on answers.
    pub fn need(&self, key: &str, proved: bool) -> Need {
        let mut s = saman::lock(&self.0);
        let at = s.next();
        let Some(t) = s.tracks.get_mut(key) else {
            // no record: only a listing of a tree that opens answers
            return Need {
                since: at,
                seen: at,
            };
        };
        if !proved || t.watch != Watch::On {
            let why = Doubt::NoProof;
            t.apply(Event::Doubt { why, at });
        }
        t.need()
    }

    /// What the rows of the tree KEY lack of NEED. Nothing: the tree is current, and no other part says so.
    pub fn lacks(&self, key: &str, need: Need) -> Lacks {
        saman::lock(&self.0)
            .tracks
            .get(key)
            .map_or(Lacks::Unknown, |t| t.lacks(need))
    }

    /// Whether the rows of the tree KEY have all that came in so far, and the watcher serves it. No proof is asked for, so
    /// nothing changes here: an event that is on its way is seen by the question itself ([`Tracks::need`]).
    pub fn settled(&self, key: &str) -> bool {
        saman::lock(&self.0)
            .tracks
            .get(key)
            .is_some_and(|t| t.watch == Watch::On && !t.late && t.current(t.need()))
    }

    /// Whether a query can ask the watcher for a proof of the tree KEY: the watch runs, and no proof of it is late.
    pub fn proves(&self, key: &str) -> bool {
        saman::lock(&self.0)
            .tracks
            .get(key)
            .is_some_and(|t| t.watch == Watch::On && !t.late)
    }

    /// The event of a proof of the tree KEY did not come in time. Whether that is new: the caller says it one time.
    pub fn proof_late(&self, key: &str) -> bool {
        let mut s = saman::lock(&self.0);
        let new = s.tracks.get(key).is_some_and(|t| !t.late);
        s.apply(key, Event::ProofLate);
        new
    }

    /// The event of a proof of the tree KEY came: its queries ask for proofs again.
    pub fn proof_came(&self, key: &str) {
        saman::lock(&self.0).apply(key, Event::ProofCame);
    }

    /// Whether the watcher serves the tree KEY.
    pub fn watched(&self, key: &str) -> bool {
        saman::lock(&self.0)
            .tracks
            .get(key)
            .is_some_and(|t| t.watch == Watch::On)
    }

    /// Whether the tree KEY has a record: it was opened since the project began.
    pub fn known(&self, key: &str) -> bool {
        saman::lock(&self.0).tracks.contains_key(key)
    }

    /// Whether the tree KEY has no watch and may ask for one ([`join`](Self::join)).
    pub fn may_join(&self, key: &str) -> bool {
        saman::lock(&self.0)
            .tracks
            .get(key)
            .is_some_and(|t| matches!(t.watch, Watch::Off { again: true, .. }))
    }

    /// The tree KEY asks for its watch, when it has none and may ask. The caller asks the watcher and says how it ended; a
    /// caller that goes away before that leaves the tree free to ask again.
    pub fn join(&self, key: &str) -> Option<Join<'_>> {
        let mut s = saman::lock(&self.0);
        let t = s.tracks.get_mut(key)?;
        if !matches!(t.watch, Watch::Off { again: true, .. }) {
            return None;
        }
        t.apply(Event::Joins);
        Some(Join {
            tracks: self,
            key: key.to_string(),
            ended: false,
        })
    }

    /// The tree KEY gave its watch up.
    pub fn evicted(&self, key: &str) {
        saman::lock(&self.0).apply(key, Event::Evicted);
    }

    /// The state of the worktree KEY, whose stage in the store is STAGE.
    pub fn state(&self, key: &str, stage: TreeStage) -> TreeState {
        if let TreeStage::Seeding(why) = stage {
            return TreeState::Seeding(why);
        }
        let s = saman::lock(&self.0);
        let Some(t) = s.tracks.get(key) else {
            // a worktree of an earlier run that nobody used since
            return TreeState::Stale(Doubt::Opened);
        };
        match (t.watch, t.cover) {
            (
                _,
                Cover::Unknown {
                    why: Doubt::Opened, ..
                },
            ) => TreeState::Stale(Doubt::Opened),
            (Watch::Off { why, .. }, _) => TreeState::Unwatched(why),
            (Watch::Joining { lost: true }, _) => TreeState::Unwatched(UnwatchedWhy::Lost),
            (Watch::Joining { lost: false }, _) => TreeState::Unwatched(UnwatchedWhy::NotWatched),
            (Watch::On, Cover::Unknown { why, .. }) => TreeState::Stale(why),
            (Watch::On, Cover::Listed { .. }) => TreeState::Live,
        }
    }
}

/// A tree that waits for its watch ([`Tracks::join`]).
pub(super) struct Join<'a> {
    tracks: &'a Tracks,
    key: String,
    ended: bool,
}

impl Join<'_> {
    /// The watcher answered: the watch RUNS, or it refused the tree.
    pub fn ended(mut self, runs: bool) {
        self.ended = true;
        let mut s = saman::lock(&self.tracks.0);
        if !runs {
            s.apply(&self.key, Event::Refused);
            return;
        }
        let at = s.next();
        s.apply(&self.key, Event::Joined { at });
        s.joined |= self.key == MAIN_TREE;
    }
}

impl Drop for Join<'_> {
    fn drop(&mut self) {
        if !self.ended {
            saman::lock(&self.tracks.0).apply(&self.key, Event::JoinCut);
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only): the record against a model of the disk, the queue and the rows.
    use super::events::EVENT_CAP;
    use super::*;
    use proptest::prelude::*;

    const TREE: &str = "w";

    impl Tracks {
        /// Whether the rows of the tree KEY have all that NEED names.
        fn current(&self, key: &str, need: Need) -> bool {
            self.lacks(key, need) == Lacks::Nothing
        }
    }

    fn save(tree: &str, n: usize) -> WatchEvent {
        WatchEvent::File {
            tree: tree.into(),
            rel: format!("f{n}"),
        }
    }

    /// The records of a project whose main checkout and one worktree are watched and listed.
    fn covered() -> Tracks {
        let t = Tracks::new();
        t.open(TREE);
        for key in [MAIN_TREE, TREE] {
            t.join(key).expect("a new tree asks").ended(true);
            let at = t.ticket();
            t.listed(key, at);
            let need = t.need(key, true);
            assert!(t.current(key, need), "{key}");
        }
        t
    }

    /// Nothing is current before a listing that began after the watch did.
    #[test]
    fn only_a_listing_after_the_join_covers_a_tree() {
        let t = Tracks::new();
        let before = t.ticket();
        t.join(MAIN_TREE).unwrap().ended(true);
        t.listed(MAIN_TREE, before);
        let need = t.need(MAIN_TREE, true);
        assert!(!t.current(MAIN_TREE, need), "the listing is older");
        let after = t.ticket();
        t.listed(MAIN_TREE, after);
        assert!(t.current(MAIN_TREE, need));
        assert_eq!(t.last_listing(MAIN_TREE), after);
    }

    /// An event is in the rows when a step that took it has written it, or when a listing began after it.
    #[test]
    fn an_event_is_current_once_it_is_written_or_listed() {
        let t = covered();
        t.push(save(MAIN_TREE, 1));
        let need = t.need(MAIN_TREE, true);
        assert!(!t.current(MAIN_TREE, need), "it is only in the queue");
        let batch = t.take();
        assert_eq!(batch.events, [save(MAIN_TREE, 1)]);
        assert!(!t.current(MAIN_TREE, need), "taken is not written");
        t.took(batch.at);
        assert!(t.current(MAIN_TREE, need), "written");
        t.push(save(MAIN_TREE, 2));
        let need = t.need(MAIN_TREE, true);
        let at = t.ticket();
        t.listed(MAIN_TREE, at);
        assert!(t.current(MAIN_TREE, need), "listed");
    }

    /// The files that the rows lack are known as long as only files changed: an event that names no file, a doubt, or more
    /// files than a record names is not known before a listing.
    #[test]
    fn the_files_that_lack_are_named_while_only_files_changed() {
        let files = |names: &[&str]| Lacks::Files(names.iter().map(|n| (*n).into()).collect());
        let t = covered();
        let lacks = |t: &Tracks| t.lacks(MAIN_TREE, t.need(MAIN_TREE, true));
        assert_eq!(lacks(&t), Lacks::Nothing);
        t.push(save(MAIN_TREE, 1));
        t.push(save(MAIN_TREE, 2));
        assert_eq!(lacks(&t), files(&["f1", "f2"]));
        t.took(t.take().at);
        assert_eq!(lacks(&t), Lacks::Nothing, "written");
        t.push(save(MAIN_TREE, 3));
        assert_eq!(lacks(&t), files(&["f3"]), "the written ones are gone");
        assert_eq!(
            t.lacks(MAIN_TREE, t.need(MAIN_TREE, false)),
            Lacks::Unknown,
            "with no proof only a listing says it"
        );

        let list = |t: &Tracks| t.listed(MAIN_TREE, t.ticket());
        list(&t);
        t.push(WatchEvent::Git {
            tree: MAIN_TREE.into(),
        });
        t.push(save(MAIN_TREE, 4));
        assert_eq!(lacks(&t), Lacks::Unknown, "git's change names no file");
        list(&t);
        assert_eq!(lacks(&t), Lacks::Nothing);
        for n in 0..=NAMED_FILES {
            t.push(save(MAIN_TREE, n));
        }
        assert_eq!(lacks(&t), Lacks::Unknown, "more than the record names");
    }

    /// A proof that did not come is said one time, and the tree asks for none until its event comes or it joins again.
    #[test]
    fn a_late_proof_is_said_once_and_ends_with_its_event() {
        let t = covered();
        assert!(t.proves(TREE) && t.settled(TREE));
        assert!(t.proof_late(TREE), "it is new");
        assert!(!t.proof_late(TREE), "it is said already");
        assert!(!t.proves(TREE) && !t.settled(TREE));
        assert!(t.proves(MAIN_TREE), "only of its own tree");
        t.proof_came(TREE);
        assert!(t.proves(TREE) && t.settled(TREE));
        assert!(t.proof_late(TREE));
        t.evicted(TREE);
        assert!(!t.proves(TREE), "no watch, no proof");
    }

    /// A worktree's step is written only when its job ended well; a job that fails leaves a doubt that a listing ends.
    #[test]
    fn a_worktrees_event_waits_for_its_job() {
        let t = covered();
        t.push(save(TREE, 1));
        let first = t.take();
        t.owes(TREE, first.at);
        t.took(first.at);
        t.push(save(TREE, 2));
        let second = t.take();
        t.owes(TREE, second.at);
        t.took(second.at);
        let need = t.need(TREE, true);
        t.paid(TREE, second.at);
        assert!(!t.current(TREE, need), "the first job has not ended");
        t.paid(TREE, first.at);
        assert!(t.current(TREE, need));
        t.doubt(TREE, Doubt::JobFailed);
        let need = t.need(TREE, true);
        assert!(!t.current(TREE, need));
        assert_eq!(
            t.state(TREE, TreeStage::Seeded),
            TreeState::Stale(Doubt::JobFailed)
        );
        let at = t.ticket();
        t.listed(TREE, at);
        assert!(t.current(TREE, need));
        assert_eq!(t.state(TREE, TreeStage::Seeded), TreeState::Live);
    }

    /// Two queries with no proof: the second one does not take the answer of the first one away.
    #[test]
    fn a_query_keeps_its_own_need() {
        let t = covered();
        let first = t.need(MAIN_TREE, false);
        assert!(!t.current(MAIN_TREE, first));
        let at = t.ticket();
        let second = t.need(MAIN_TREE, false);
        t.listed(MAIN_TREE, at);
        assert!(t.current(MAIN_TREE, first));
        assert!(!t.current(MAIN_TREE, second), "its listing is older");
    }

    /// The watch's ways: refused is not asked again, lost is, a join that is cut is, and a loss during a join stays one.
    #[test]
    fn a_watch_is_asked_for_again_only_after_a_loss_or_a_cut() {
        let t = Tracks::new();
        t.open(TREE);
        let state = |t: &Tracks| t.state(TREE, TreeStage::Seeded);
        assert_eq!(state(&t), TreeState::Stale(Doubt::Opened));
        drop(t.join(TREE).expect("a new tree asks"));
        let j = t.join(TREE).expect("the first ask was cut");
        assert!(t.join(TREE).is_none(), "one ask at a time");
        j.ended(false);
        assert!(t.join(TREE).is_none(), "a refused tree does not ask again");
        let at = t.ticket();
        t.listed(TREE, at);
        assert_eq!(state(&t), TreeState::Unwatched(UnwatchedWhy::NotWatched));
        let lost = || WatchEvent::Lost {
            tree: TREE.into(),
            why: "gone".into(),
        };
        let t = covered();
        t.push(lost());
        assert!(!t.watched(TREE));
        assert_eq!(t.take().lost.len(), 1);
        let j = t.join(TREE).expect("a lost tree asks");
        t.push(lost());
        j.ended(true);
        assert!(!t.watched(TREE), "it was lost again before the answer");
        t.join(TREE).unwrap().ended(true);
        assert!(t.watched(TREE));
        t.evicted(TREE);
        assert_eq!(state(&t), TreeState::Unwatched(UnwatchedWhy::Evicted));
        assert!(t.join(TREE).is_none(), "an evicted tree does not ask again");
    }

    /// A queue that ran over keeps the lost trees and the moved rules, and every tree needs a listing after the last event
    /// that it did not keep.
    #[test]
    fn a_queue_that_ran_over_is_a_doubt_of_every_tree() {
        let t = covered();
        t.push(WatchEvent::Rules { tree: TREE.into() });
        for n in 0..=EVENT_CAP {
            t.push(save(MAIN_TREE, n));
        }
        let between = t.ticket();
        for key in [MAIN_TREE, TREE] {
            t.listed(key, between);
        }
        // the queue is one overflow and drops this one: the listing above is too old for it
        t.push(save(MAIN_TREE, 7));
        let need = t.need(MAIN_TREE, true);
        let batch = t.take();
        assert_eq!(batch.events, [WatchEvent::Overflow]);
        assert!(batch.rules.contains(TREE));
        t.took(batch.at);
        assert!(!t.current(MAIN_TREE, need));
    }

    /// The rules: a `.gitignore` is a doubt of its own tree, the repository's search file of every tree.
    #[test]
    fn moved_rules_are_a_doubt() {
        let file = |tree: &str, rel: &str| WatchEvent::File {
            tree: tree.into(),
            rel: rel.into(),
        };
        let t = covered();
        t.push(file(TREE, "sub/.gitignore"));
        assert_eq!(
            t.state(TREE, TreeStage::Seeded),
            TreeState::Stale(Doubt::Rules)
        );
        let need = t.need(MAIN_TREE, true);
        assert!(t.current(MAIN_TREE, need), "the other tree has no doubt");
        t.push(file(MAIN_TREE, hrafn::files::REPO_FILE));
        for key in [MAIN_TREE, TREE] {
            let need = t.need(key, true);
            assert!(!t.current(key, need), "{key}");
        }
    }

    /// A step of the model below, by the tree it concerns (0: the main checkout, 1: the worktree) and a file.
    #[derive(Clone, Copy, Debug)]
    enum Op {
        Edit(usize, usize),
        Overflow,
        Lose(usize),
        JoinBegins(usize),
        JoinEnds(usize),
        Step { ok: bool },
        JobEnds { ok: bool },
        ListingBegins(usize),
        ListingEnds(usize, bool),
        Query(usize, bool),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            5 => (0..2usize, 0..3usize).prop_map(|(t, f)| Op::Edit(t, f)),
            1 => Just(Op::Overflow),
            1 => (0..2usize).prop_map(Op::Lose),
            2 => (0..2usize).prop_map(Op::JoinBegins),
            2 => (0..2usize).prop_map(Op::JoinEnds),
            4 => any::<bool>().prop_map(|ok| Op::Step { ok }),
            4 => prop::bool::weighted(0.7).prop_map(|ok| Op::JobEnds { ok }),
            3 => (0..2usize).prop_map(Op::ListingBegins),
            3 => (0..2usize, prop::bool::weighted(0.8)).prop_map(|(t, ok)| Op::ListingEnds(t, ok)),
            5 => (0..2usize, prop::bool::weighted(0.8)).prop_map(|(t, p)| Op::Query(t, p)),
        ]
    }

    proptest! {
        /// After any order of edits, losses, joins, steps, jobs and listings: a tree that is current has in its rows every
        /// edit that was made before the query's proof. And a listing with nothing after it makes each tree current.
        #[test]
        fn a_current_tree_has_every_edit(ops in prop::collection::vec(op(), 1..80)) {
            let keys = [MAIN_TREE, TREE];
            let t = Tracks::new();
            t.open(TREE);
            // the version of each file on the disk, and the one in the rows
            let (mut disk, mut rows) = ([[0u32; 3]; 2], [[0u32; 3]; 2]);
            // the watcher's side: whether it tells of the tree's edits
            let mut tells = [false; 2];
            let mut joins: [Option<Join<'_>>; 2] = [None, None];
            let mut listings: [Option<(u64, [u32; 3])>; 2] = [None, None];
            // what a failed step keeps, and the worktree's jobs
            let mut kept: Vec<WatchEvent> = Vec::new();
            let mut jobs: Vec<(u64, Vec<usize>)> = Vec::new();
            for op in ops {
                match op {
                    Op::Edit(k, f) => {
                        disk[k][f] += 1;
                        if tells[k] {
                            t.push(save(keys[k], f));
                        }
                    }
                    Op::Overflow => t.push(WatchEvent::Overflow),
                    Op::Lose(k) => {
                        tells[k] = false;
                        t.push(WatchEvent::Lost { tree: keys[k].into(), why: "gone".into() });
                    }
                    Op::JoinBegins(k) => {
                        if joins[k].is_none() {
                            joins[k] = t.join(keys[k]);
                        }
                    }
                    Op::JoinEnds(k) => {
                        if let Some(j) = joins[k].take() {
                            tells[k] = true;
                            j.ended(true);
                            // a loss that came before the answer ends the watch too
                            tells[k] = t.watched(keys[k]);
                        }
                    }
                    Op::Step { ok } => {
                        let batch = t.take();
                        kept.extend(batch.events);
                        if !ok {
                            continue;
                        }
                        let mut left = Vec::new();
                        for ev in kept.drain(..) {
                            let WatchEvent::File { tree, rel } = ev else { continue };
                            let f: usize = rel[1..].parse().unwrap();
                            if tree == MAIN_TREE {
                                rows[0][f] = disk[0][f];
                            } else {
                                left.push(f);
                            }
                        }
                        if !left.is_empty() {
                            t.owes(TREE, batch.at);
                            jobs.push((batch.at, left));
                        }
                        t.took(batch.at);
                    }
                    Op::JobEnds { ok } => {
                        let Some((at, files)) = jobs.pop() else { continue };
                        if ok {
                            files.iter().for_each(|f| rows[1][*f] = disk[1][*f]);
                            t.paid(TREE, at);
                        } else {
                            t.doubt(TREE, Doubt::JobFailed);
                        }
                    }
                    Op::ListingBegins(k) => listings[k] = Some((t.ticket(), disk[k])),
                    Op::ListingEnds(k, ok) => {
                        if let Some((at, files)) = listings[k].take()
                            && ok
                        {
                            // a row that a later save wrote stays the save's
                            for (row, listed) in rows[k].iter_mut().zip(files) {
                                *row = (*row).max(listed);
                            }
                            t.listed(keys[k], at);
                        }
                    }
                    Op::Query(k, proved) => {
                        let need = t.need(keys[k], proved);
                        if t.current(keys[k], need) {
                            prop_assert_eq!(rows[k], disk[k], "{} is current", keys[k]);
                        }
                    }
                }
            }
            for key in keys {
                let need = t.need(key, false);
                prop_assert!(!t.current(key, need), "with no proof only a listing answers");
                let at = t.ticket();
                t.listed(key, at);
                prop_assert!(t.current(key, need), "a listing covers {}", key);
            }
        }
    }
}
