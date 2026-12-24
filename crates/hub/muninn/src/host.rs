//! What the search service asks of the hub ([`Host`], which extends [`Base`]).  The hub implements it on its front; the
//! service never names the front.  One runtime database serves both the kept keys and the seen text of a hook session.

use crate::embed::ProviderEmbedder;
use crate::search::history::graph::CommitLinks;
use hattr::host::{Base, Boxed};
use norn::write::memory::anchors::{FileAnchor, Verdict};
use runstav::wire::Error;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A `vectors` provider (another machine's `embed serve`), as the gateway has it now.
pub struct VectorsProvider {
    pub id: String,
    pub url: String,
    /// The bearer token its `key_env` handed over; none: a request goes without one.
    pub token: Option<hulda::Secret<String>>,
    /// Texts may be sent to it.
    pub trusted: bool,
}

/// What the user's editor holds and has not saved.
#[derive(Clone, Debug, Default)]
pub struct EditorTexts {
    /// Each file of the checkout that has such a text, by its path below the root.
    pub texts: hrafn::aside::Unsaved,
    /// The journal ids of the documents with such a text that the branch's trunk gives no path: a file that it does not
    /// know yet, or the old journal of a file that is gone (nothing removes a journal). The id of a new file is
    /// `skra::doc_id_of` of its full path.
    pub unplaced: Vec<u64>,
}

/// The files that the records' anchors name.
#[derive(Clone, Debug)]
pub struct Anchored {
    /// The folder whose files the records name.
    pub folder: PathBuf,
    /// The file anchors of the memories that are current.
    pub anchors: Vec<FileAnchor>,
}

/// What the search service does to a project: the hub keeps the list of the projects that are open, and the service, which
/// opens and closes them, tells it each step. An epoch names one opening ([`Host::project_moved`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectMove {
    /// It is being opened; its main checkout is ROOT.
    Opens { root: PathBuf },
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenFail {
    /// Its folder is not there.
    Gone,
    /// The deny-list, or the rule for a root, refuses its folder.
    Denied,
    /// Its index cannot be opened.
    Index,
}

/// Why a project is closed and opened again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reopen {
    /// The deny-list moved and touches it.
    DenyListMoved,
    /// The engine or a model was installed.
    EngineInstalled,
    /// Its base is another checkout.
    BaseMoved,
}

/// What the search service asks of the hub.
pub trait Host: Base {
    /// The search does M to the project ID. The answer is the epoch of the opening that the hub's list has for it now (none:
    /// it has none), or the hub's refusal in words: a project whose [`ProjectMove::Opens`] is refused is not opened.
    fn project_moved(&self, id: &str, m: ProjectMove) -> Result<Option<u64>, String>;
    fn door(&self) -> norn::project::Door;
    /// The names under which the settings of the project of AT are kept; an error is never "no project".
    fn project_names<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>>;
    /// A sandboxed job wrote in the repository of ROOT, so git runs there only in a sandbox.  True when the answer
    /// cannot be read.
    fn is_touched<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool>;
    /// The tasks, plans and sessions that the commits SHAS name in `work.db` (none when it has no graph or the read
    /// fails).
    fn commit_links(&self, shas: Vec<String>) -> Boxed<'_, HashMap<String, CommitLinks>>;
    /// The servers of CHAIN that can embed, as the gateway has them now.
    fn embedders(
        &self,
        chain: &[hattr::providers::ChainStep],
    ) -> Result<Vec<ProviderEmbedder>, Error>;
    /// The vector providers.
    fn vectors(&self) -> Vec<VectorsProvider>;
    /// What changes when a vector provider, its URL, its trust or its key does.
    fn vectors_stamp(&self) -> Vec<String>;
    /// Provider ID's URL, as the gateway's table has it.
    fn provider_base(&self, id: &str) -> Option<String>;
    fn ledger(&self) -> Arc<dyn bifrost::engine::Ledger>;
    fn runtime_db(&self) -> Option<urdr::Handle>;
    /// The texts of the overlay that the session SESSION has in the worktree ROOT (none when it has none).
    fn overlay_texts<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<hrafn::aside::Overlaid>>;
    /// The texts under ROOT that the user's editor holds and has not saved.
    fn unsaved_texts<'a>(&'a self, root: &'a Path) -> Boxed<'a, villa::Result<EditorTexts>>;
    /// The anchored files; none when no mirror gives the records' folder.
    fn file_anchors(&self) -> Boxed<'_, villa::Result<Option<Anchored>>>;
    /// Writes what a look at the anchored files found.
    fn settle_anchors(&self, verdicts: Vec<Verdict>) -> Boxed<'_, villa::Result<()>>;
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn project_moved(&self, id: &str, m: ProjectMove) -> Result<Option<u64>, String> {
        (**self).project_moved(id, m)
    }
    fn door(&self) -> norn::project::Door {
        (**self).door()
    }
    fn project_names<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        (**self).project_names(at)
    }
    fn is_touched<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool> {
        (**self).is_touched(root)
    }
    fn commit_links(&self, shas: Vec<String>) -> Boxed<'_, HashMap<String, CommitLinks>> {
        (**self).commit_links(shas)
    }
    fn embedders(
        &self,
        chain: &[hattr::providers::ChainStep],
    ) -> Result<Vec<ProviderEmbedder>, Error> {
        (**self).embedders(chain)
    }
    fn vectors(&self) -> Vec<VectorsProvider> {
        (**self).vectors()
    }
    fn vectors_stamp(&self) -> Vec<String> {
        (**self).vectors_stamp()
    }
    fn provider_base(&self, id: &str) -> Option<String> {
        (**self).provider_base(id)
    }
    fn ledger(&self) -> Arc<dyn bifrost::engine::Ledger> {
        (**self).ledger()
    }
    fn runtime_db(&self) -> Option<urdr::Handle> {
        (**self).runtime_db()
    }
    fn overlay_texts<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<hrafn::aside::Overlaid>> {
        (**self).overlay_texts(session, root)
    }
    fn unsaved_texts<'a>(&'a self, root: &'a Path) -> Boxed<'a, villa::Result<EditorTexts>> {
        (**self).unsaved_texts(root)
    }
    fn file_anchors(&self) -> Boxed<'_, villa::Result<Option<Anchored>>> {
        (**self).file_anchors()
    }
    fn settle_anchors(&self, verdicts: Vec<Verdict>) -> Boxed<'_, villa::Result<()>> {
        (**self).settle_anchors(verdicts)
    }
}
