//! What the search service asks of the hub ([`Host`], which extends [`Reader`]).  The hub implements it on its front; the
//! service never names the front.

use crate::embed::ProviderEmbedder;
use crate::far::any_path;
use crate::search::history::graph::CommitLinks;
use hattr::host::{Boxed, Reader};
use hattr::overrides::Override;
use norn::write::memory::anchors::{FileAnchor, Verdict};
use runstav::methods::search::ChainEntry;
use runstav::wire::Error;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use texts::{EditorHeld, HeldText, TextHash};

pub mod texts;

/// A `vectors` provider (another machine's `embed serve`), as the gateway has it now.
pub struct VectorsProvider {
    pub id: String,
    pub url: String,
    /// The bearer token its `key_env` handed over; none: a request goes without one.
    pub token: Option<hulda::Secret<String>>,
    /// Texts may be sent to it.
    pub trusted: bool,
}

/// How long a query, or a call that writes, waits for the unsaved text of the editor. The read is a look at a few
/// journals; only with text to take it is a job of the stream store's writer too, which other work or a slow disk can
/// hold.
pub const EDITOR_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// What the user's editor holds and has not saved.
#[derive(Clone, Debug, Default)]
pub struct EditorTexts {
    /// Each file of the checkout that has such a text, by its path below the root: the whole text, as the editor shows it.
    pub texts: hrafn::aside::Unsaved,
    /// The ids of the journals that cannot be read and that name no file. The id of a file's journal is
    /// `skra::doc_id_of` of its full path.
    pub unplaced: Vec<u64>,
    /// The files whose text in the editor is not known, each by its path below the root with why. They have no entry in
    /// `texts`.
    pub unknown: Vec<(String, WhyNotKnown)>,
}

/// Why the editor's text of a file is not known.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhyNotKnown {
    /// In words.
    pub words: String,
    /// Git ignores the file: a question that leaves such files out does not miss it.
    pub ignored: bool,
}

impl From<&str> for WhyNotKnown {
    fn from(words: &str) -> WhyNotKnown {
        words.to_owned().into()
    }
}

impl From<String> for WhyNotKnown {
    fn from(words: String) -> WhyNotKnown {
        WhyNotKnown {
            words,
            ignored: false,
        }
    }
}

/// The files that the records' anchors name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchored {
    /// The folder whose files the records name.
    #[serde(with = "any_path")]
    pub folder: PathBuf,
    /// The file anchors of the memories that are current.
    pub anchors: Vec<FileAnchor>,
}

/// What the search service does to a project: the hub keeps the list of the projects that are open, and the service, which
/// opens and closes them, tells it each step. An epoch names one opening ([`Host::project_moved`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectMove {
    /// It is being opened; its main checkout is ROOT. BY_NAME: the user asks for its index, and no question needs it.
    Opens {
        #[serde(with = "any_path")]
        root: PathBuf,
        by_name: bool,
    },
    /// It has an index, is not open, and is being opened with nobody who waits for it: a question about it was answered with
    /// "not now". Its main checkout is ROOT. Refused, with the reason, when it opens or is open, and when it is closed for
    /// a reason that is still there.
    OpensUnasked {
        #[serde(with = "any_path")]
        root: PathBuf,
    },
    /// The opening EPOCH ended well.
    Opened { epoch: u64 },
    /// The opening EPOCH failed.
    OpenFailed { epoch: u64, why: OpenFail },
    /// It was closed to be opened again, and the open did not begin.
    NotOpened { why: OpenFail },
    /// It is being closed, to be opened again.
    Reopens { why: Reopen },
    /// The user deletes its index.
    Deletes,
    /// The opening EPOCH is closed.
    Closed { epoch: u64 },
}

/// Why a project is not open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpenFail {
    /// Its folder is not there.
    Gone,
    /// The deny-list, or the rule for a root, refuses its folder.
    Denied,
    /// Its index cannot be opened.
    Index,
}

/// Why a project is closed and opened again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reopen {
    /// The deny-list moved and touches it.
    DenyListMoved,
    /// The engine or a model was installed.
    EngineInstalled,
    /// Its base is another checkout.
    BaseMoved,
    /// `search.rules` or `search.off` has another value for it.
    SettingsMoved,
}

/// The project that a folder is in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectIs {
    /// Its main checkout.
    #[serde(with = "any_path")]
    pub root: PathBuf,
    /// The id that its index and its settings are kept under.
    pub id: String,
}

/// Which project a folder is in is not known now. It never means "in no project": who takes it for that uses the wrong
/// rules or the wrong index.
#[derive(Debug)]
pub struct Unknown(pub villa::Error);

impl std::fmt::Display for Unknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for Unknown {}

/// Who knows the projects.
pub trait WhichProject: Send + Sync {
    /// The project that FOLDER is in.
    fn which_project<'a>(&'a self, folder: &'a Path) -> Boxed<'a, Result<ProjectIs, Unknown>>;
}

impl WhichProject for norn::project::Door {
    fn which_project<'a>(&'a self, folder: &'a Path) -> Boxed<'a, Result<ProjectIs, Unknown>> {
        Box::pin(async move {
            let who = self.identify(folder).await.map_err(Unknown)?;
            Ok(ProjectIs {
                root: who.root,
                id: who.id,
            })
        })
    }
}

/// What the gateway has for the search, as one answer.
pub struct Providers {
    /// The servers of the chain that can embed, or why the gateway cannot say it.
    pub embedders: Result<Vec<ProviderEmbedder>, Error>,
    /// The vector providers.
    pub vectors: Vec<VectorsProvider>,
    /// What changes when a vector provider, its URL, its trust or its key does. Read before `vectors`: a key that lands
    /// between the two is in the providers and not yet in the stamp, so the next question opens the project once more, never
    /// the reverse.
    pub vectors_stamp: Vec<String>,
}

/// What the search service asks of the hub. Each question and each answer is a value of its own, so that the two can be two
/// processes: no handle of a database, no shared state, and no answer without a wait.
pub trait Host: Reader + WhichProject {
    /// The search does M to the project ID. The step counts from this call, whether the answer is awaited or not, so the
    /// steps of one project count in the order of the calls. The answer is the epoch of the opening that the hub's list has
    /// for it now (none: it has none), or the hub's refusal in words: a project whose [`ProjectMove::Opens`] is refused is
    /// not opened. The future borrows nothing: the step is done, or is on its way, when this returns.
    fn project_moved(
        &self,
        id: &str,
        m: ProjectMove,
    ) -> Boxed<'static, Result<Option<u64>, String>>;
    /// The names under which [`Reader::reads`] has the settings of the project of AT: its id, which has the values of its
    /// files, then the name of its folder, under which a client may have sent some. The files are read before the answer,
    /// so what they say counts for the reads after it. An error is never "no project".
    fn settings_of<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>>;
    /// A sandboxed job wrote in the repository of ROOT, so git runs there only in a sandbox.  True when the answer
    /// cannot be read.
    fn is_touched<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool>;
    /// The tasks, plans and sessions that the commits SHAS name in `work.db` (none when it has no graph or the read
    /// fails).
    fn commit_links(&self, shas: Vec<String>) -> Boxed<'_, HashMap<String, CommitLinks>>;
    /// What the gateway has now: the servers of CHAIN that can embed, and the vector providers.
    fn providers(&self, chain: Vec<hattr::providers::ChainStep>) -> Boxed<'_, Providers>;
    /// What the job JOB has spent so far (USD).
    fn spent<'a>(&'a self, job: &'a str) -> Boxed<'a, Result<f64, String>>;
    /// Records one request that ended.
    fn record_spend(&self, row: bifrost::engine::SpendRow) -> Boxed<'_, ()>;
    /// Each of ROWS as the user's setting for every project, in place of the one of its name.
    fn put_settings(&self, rows: Vec<Override>) -> Boxed<'_, Result<(), Error>>;
    /// The texts of the overlay that the session SESSION has in the worktree ROOT (none when it has none), without those
    /// whose hash is in KNOWN ([`texts`]).
    fn overlay_texts<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<Vec<HeldText>>>;
    /// The paths of that overlay.
    fn overlay_paths<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<Vec<String>>>;
    /// The texts under ROOT that the user's editor holds and has not saved, without those whose hash is in KNOWN.
    fn unsaved_texts<'a>(
        &'a self,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<EditorHeld>>;
    /// The anchored files; none when no mirror gives the records' folder.
    fn file_anchors(&self) -> Boxed<'_, villa::Result<Option<Anchored>>>;
    /// Writes what a look at the anchored files found.
    fn settle_anchors(&self, verdicts: Vec<Verdict>) -> Boxed<'_, villa::Result<()>>;
    /// The chain of the hub's entity embedder can be another one now: a model or the engine came or went. With RETRY the user
    /// also wants each embedder of it that does not answer asked again at once.
    fn chain_moved(&self, retry: bool) -> Boxed<'_, ()>;
    /// That chain as its last step left it, each entry's state.
    fn chain_entries(&self) -> Boxed<'_, Result<Vec<ChainEntry>, Error>>;
    /// The packs' parsers were loaded again here. The hub has parsers of its own, and has loaded them again when it answers.
    fn packs_loaded(&self) -> Boxed<'_, Result<(), Error>>;
}

/// The hub's spend store, for the parts of the search that send texts away. They live as long as a project and hold no hub:
/// after its end nothing is recorded.
pub(crate) struct Spend(pub Weak<dyn Host>);

impl bifrost::engine::Ledger for Spend {
    fn spent(&self, job: &str) -> bifrost::engine::BoxFuture<'_, Result<f64, String>> {
        let job = job.to_owned();
        Box::pin(async move {
            let host = self.0.upgrade().ok_or("the hub has ended")?;
            host.spent(&job).await
        })
    }
    fn record(&self, row: bifrost::engine::SpendRow) -> bifrost::engine::BoxFuture<'_, ()> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(host) => host.record_spend(row).await,
                None => tracing::warn!("search: the hub has ended: a request is not recorded"),
            }
        })
    }
}

impl<H: WhichProject + ?Sized> WhichProject for Arc<H> {
    fn which_project<'a>(&'a self, folder: &'a Path) -> Boxed<'a, Result<ProjectIs, Unknown>> {
        (**self).which_project(folder)
    }
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn project_moved(
        &self,
        id: &str,
        m: ProjectMove,
    ) -> Boxed<'static, Result<Option<u64>, String>> {
        (**self).project_moved(id, m)
    }
    fn settings_of<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        (**self).settings_of(at)
    }
    fn is_touched<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool> {
        (**self).is_touched(root)
    }
    fn commit_links(&self, shas: Vec<String>) -> Boxed<'_, HashMap<String, CommitLinks>> {
        (**self).commit_links(shas)
    }
    fn providers(&self, chain: Vec<hattr::providers::ChainStep>) -> Boxed<'_, Providers> {
        (**self).providers(chain)
    }
    fn spent<'a>(&'a self, job: &'a str) -> Boxed<'a, Result<f64, String>> {
        (**self).spent(job)
    }
    fn record_spend(&self, row: bifrost::engine::SpendRow) -> Boxed<'_, ()> {
        (**self).record_spend(row)
    }
    fn put_settings(&self, rows: Vec<Override>) -> Boxed<'_, Result<(), Error>> {
        (**self).put_settings(rows)
    }
    fn overlay_texts<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<Vec<HeldText>>> {
        (**self).overlay_texts(session, root, known)
    }
    fn overlay_paths<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<Vec<String>>> {
        (**self).overlay_paths(session, root)
    }
    fn unsaved_texts<'a>(
        &'a self,
        root: &'a Path,
        known: Vec<TextHash>,
    ) -> Boxed<'a, villa::Result<EditorHeld>> {
        (**self).unsaved_texts(root, known)
    }
    fn file_anchors(&self) -> Boxed<'_, villa::Result<Option<Anchored>>> {
        (**self).file_anchors()
    }
    fn settle_anchors(&self, verdicts: Vec<Verdict>) -> Boxed<'_, villa::Result<()>> {
        (**self).settle_anchors(verdicts)
    }
    fn chain_moved(&self, retry: bool) -> Boxed<'_, ()> {
        (**self).chain_moved(retry)
    }
    fn chain_entries(&self) -> Boxed<'_, Result<Vec<ChainEntry>, Error>> {
        (**self).chain_entries()
    }
    fn packs_loaded(&self) -> Boxed<'_, Result<(), Error>> {
        (**self).packs_loaded()
    }
}
