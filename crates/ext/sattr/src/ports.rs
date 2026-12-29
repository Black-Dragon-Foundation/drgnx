//! What the API asks the editor about documents, settings scopes, agents and rights. Each port is `Send + Sync`: an
//! extension's thread calls it. A method returns a value or a snapshot, never a guard; it does bounded work on data that
//! its owner holds, and never waits for the UI thread.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mal::rights::RightSet;
use skra::WriterId;

use crate::Place;

/// What the owner of the documents says of one.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct DocFacts {
    /// The root of its project; none: it is in no project.
    pub project: Option<PathBuf>,
    /// Its file; none: a text without one.
    pub path: Option<PathBuf>,
    /// Its file is on the deny list, or the list cannot be judged now: no extension sees it.
    pub hidden: bool,
}

/// What an agent wants to do; the host's record of the agent says whether it may.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AgentAct<'a> {
    Read(u64),
    Change(u64),
    ReadSetting(&'a str),
    SetSetting(&'a str),
    Ask,
    Show,
    Run(&'a str),
}

/// The editor's documents, views, tiles and agents, as far as a right depends on them.
pub trait Facts: Send + Sync {
    /// None: no such document is open.
    fn document(&self, doc: u64) -> Option<DocFacts>;

    /// The document that VIEW shows now.
    fn view_document(&self, view: u64) -> Option<u64>;

    /// The open documents of the project at PROJECT.
    fn open_documents(&self, project: &Path) -> Vec<u64>;

    /// The window that TILE is in now; none: the tile is gone.
    fn window_of(&self, tile: u64) -> Option<u64>;

    /// Whether AGENT may do ACT: the rights that its owner gave it, cut by those of the user of the project.
    fn agent_may(&self, agent: &str, act: AgentAct<'_>) -> bool;

    /// The scope that settings are read in at PLACE.
    fn scope(&self, place: &Place) -> skipan::Scope;
}

/// One change of a text: DEL chars at AT become INS. The positions are those of the version that the edit names.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Change {
    pub at: usize,
    pub del: usize,
    pub ins: String,
}

/// One version of a document's text. It does not change, and reading it takes no lock of the documents' owner.
pub trait TextSnapshot: Send + Sync {
    fn version(&self) -> u64;

    /// The chars from START to END (clamped to the text), at most MAX_BYTES bytes of them, and the char where the next
    /// part starts.
    fn read(&self, start: usize, end: usize, max_bytes: usize) -> (usize, String);
}

/// The open documents, as an extension reads and changes them.
pub trait Documents: Send + Sync {
    /// The text of document DOC, as it is now.
    /// The owner takes its lock only to clone the text's tree, and copies nothing under it.
    fn snapshot(&self, doc: u64) -> villa::Result<Arc<dyn TextSnapshot>>;

    fn language(&self, doc: u64) -> villa::Result<String>;

    fn writers(&self, doc: u64) -> villa::Result<Vec<WriterId>>;

    /// All CHANGES to VERSION of DOC as one undo step by BY, or none; the new version. `Conflict` when VERSION is not
    /// the version now, or when what DOC is (EXPECT: its project, file and whether it is hidden) changed: the owner
    /// compares both in the same hold as the edit. `Refused` on a read-only document, `Invalid` past the end.
    fn edit(
        &self,
        b: &saman::Blocking,
        doc: u64,
        expect: &DocFacts,
        version: u64,
        by: WriterId,
        changes: &[Change],
    ) -> villa::Result<u64>;

    /// The user's selections in VIEW now, as `(anchor, head)` in chars.
    fn cursors(&self, view: u64) -> villa::Result<Vec<(usize, usize)>>;

    /// The text of the rows ROWS of the view's document, each with its newline, at most MAX_BYTES bytes.
    fn projection(&self, view: u64, rows: Range<usize>, max_bytes: usize) -> villa::Result<String>;
}

/// The rights of one version of one extension, as they are now.
pub trait Rights: Send + Sync {
    fn now(&self) -> Arc<RightSet>;
}

/// A table that its owner writes and others read as a value that does not change (as `skipan` does for settings).
pub struct Table<T>(Mutex<Arc<T>>);

impl<T: Default> Default for Table<T> {
    fn default() -> Table<T> {
        Table(Mutex::new(Arc::new(T::default())))
    }
}

impl<T> Table<T> {
    /// The table as it is now.
    pub fn now(&self) -> Arc<T> {
        Arc::clone(&saman::lock(&self.0))
    }

    /// Changes the table with F. Who holds the table of before keeps it unchanged: it is copied then, and only then.
    pub fn change<R>(&self, f: impl FnOnce(&mut T) -> R) -> R
    where
        T: Clone,
    {
        f(Arc::make_mut(&mut saman::lock(&self.0)))
    }
}
