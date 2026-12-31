//! What the streams, the undo and the git actions ask of the hub ([`Host`]).  The hub implements it on its front; these
//! services never name the front.  The hosts below give the rest (the writer, the settings, the bus, the editors, the
//! jobs).

use hattr::host::Boxed;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Why the user keeps a path out, for each path that was asked ([`Host::refusals`]).
pub type Refusals = Vec<Option<String>>;

/// A question to the language server of one file. Lines count from 0 and columns are bytes of UTF-8.
#[derive(Clone, Debug)]
pub struct ServerAsk {
    pub root: PathBuf,
    /// The file that the question is about, with its root before it.
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
    pub what: ServerWhat,
    /// The texts that lie over the disk for the session that asks, by path with the root before it. None of a file
    /// that the deny list keeps out.
    pub texts: std::sync::Arc<std::collections::BTreeMap<PathBuf, String>>,
}

/// What [`ServerAsk`] asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerWhat {
    Rename(String),
    Definition,
    /// The declaration too.
    References,
    Hover,
    /// The problems of the whole file; the place says nothing.
    Problems,
    /// The edits of the server's action of this kind over the whole file (`source.organizeImports`): none where it offers
    /// no such change. The place says nothing.
    Source(String),
}

/// A place that a server names, with the text that goes with it: the new text of an edit, the message of a problem.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerPlace {
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_column: u32,
    pub text: String,
}

/// What a server answered, whole: a cut list and a view that the server did not see are errors.
#[derive(Clone, Debug, Default)]
pub struct ServerSaid {
    pub places: Vec<ServerPlace>,
    /// The mark ([`eitri::text_mark`]) of each text that the places of a rename were read over.
    pub marks: Vec<(PathBuf, String)>,
    /// The text of a hover.
    pub text: Option<String>,
}

/// Whether a path may be shown or told now: `files/private`.
pub trait Shown: Send + Sync {
    fn privacy<'a>(
        &'a self,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<runstav::methods::files::Privacy>>>;

    /// [`Shown::privacy`] for the change tool in the worktree ROOT: while ROOT stands, a file in a folder that is not there
    /// yet is judged by the nearest folder that is. Without it, the answer of [`Shown::privacy`].
    fn privacy_below<'a>(
        &'a self,
        _root: PathBuf,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<runstav::methods::files::Privacy>>> {
        self.privacy(paths)
    }
}

/// What the edit history asks of the hub.
pub trait Host: einherjar::host::Host + Shown {
    /// The operation list, opened at its first use.
    fn operations<'a>(&'a self) -> Boxed<'a, villa::Result<Arc<crate::ops::Ops>>>;
    /// The streams service's one holder.
    fn streams(&self) -> &crate::streams::Hub;
    /// The worktrees a revert holds.
    fn reverts(&self) -> &crate::undo::revert::Reverts;
    /// How far the task is that keeps the held checkouts in their projects' watchers.
    fn followed(&self) -> &crate::streams::tap::Followed;
    /// The git remote commands that run.
    fn remotes(&self) -> &crate::git_actions::Remotes;
    /// EVENT with DATA to the editor of connection CONN only; false when it is gone.
    fn send_to(&self, conn: u64, event: &str, data: serde_json::Value) -> bool;
    /// The hub's disks: every store joins them, so the pressure of a disk is one state for all.
    fn disks(&self) -> urdr::disk::Disks;
    /// The grammars the index parses with now, for an overlay's `check`.
    fn parser_set(&self) -> Arc<hrafn::chunk::ParserSet>;
    /// What the session KEY was sent by its reads (the seen ledger).
    fn seen<'a>(&'a self, key: String) -> Boxed<'a, villa::Result<Vec<hefill::ledger::Sent>>>;
    /// For each of PATHS, in their order, why its text is not shown and the file not written: it is on the deny list in
    /// force. `None`: it is not. One look for all of them. An error says that nobody knows what the list keeps out now:
    /// then none of them is read or written, and none of them is called denied.
    fn refusals<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Refusals>>;
    /// [`Host::refusals`] for what an agent reads or writes: a file with the name of a secret is kept from it too
    /// (`muninn::search::methods::agent_refusals`). The ops of an overlay ask this one, never the plain list.
    fn agent_refusals<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Refusals>>;
    /// Moves when another deny list is in force, the list got a problem or lost it, or a look at it has an answer again.
    /// None: this host has no word of it.
    fn deny_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>>;
    /// The texts under ROOT that the user's editor holds and has not saved: `tx` does not write over them.
    fn editor_unsaved<'a>(
        &'a self,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<muninn::host::EditorTexts>>;
    /// The language server of the file PATH of ROOT (with its root before it): its id, or why it cannot run here (off,
    /// not installed, the folder not trusted), with its id and what turns it on; an empty text where no pack names a
    /// server for the file. A server that can run and does not answer is an error of [`Host::server_ask`], never a
    /// reason here.
    fn server_here<'a>(
        &'a self,
        _root: &'a Path,
        _path: &'a Path,
    ) -> Boxed<'a, Result<String, String>> {
        Box::pin(async { Err(String::new()) })
    }
    /// The answer of the server of ASK's file, over ASK's texts. An error when it gives no whole answer: it is not
    /// ready within `servers.wait`, it ended, or the list was cut.
    fn server_ask<'a>(&'a self, _ask: ServerAsk) -> Boxed<'a, villa::Result<ServerSaid>> {
        Box::pin(async {
            Err(villa::Error::unavailable(
                "this hub runs no language server",
            ))
        })
    }
}

impl<H: Shown + ?Sized> Shown for Arc<H> {
    fn privacy_below<'a>(
        &'a self,
        root: PathBuf,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<runstav::methods::files::Privacy>>> {
        (**self).privacy_below(root, paths)
    }
    fn privacy<'a>(
        &'a self,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<runstav::methods::files::Privacy>>> {
        (**self).privacy(paths)
    }
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn operations<'a>(&'a self) -> Boxed<'a, villa::Result<Arc<crate::ops::Ops>>> {
        (**self).operations()
    }
    fn streams(&self) -> &crate::streams::Hub {
        (**self).streams()
    }
    fn reverts(&self) -> &crate::undo::revert::Reverts {
        (**self).reverts()
    }
    fn followed(&self) -> &crate::streams::tap::Followed {
        (**self).followed()
    }
    fn remotes(&self) -> &crate::git_actions::Remotes {
        (**self).remotes()
    }
    fn send_to(&self, conn: u64, event: &str, data: serde_json::Value) -> bool {
        (**self).send_to(conn, event, data)
    }
    fn disks(&self) -> urdr::disk::Disks {
        (**self).disks()
    }
    fn parser_set(&self) -> Arc<hrafn::chunk::ParserSet> {
        (**self).parser_set()
    }
    fn seen<'a>(&'a self, key: String) -> Boxed<'a, villa::Result<Vec<hefill::ledger::Sent>>> {
        (**self).seen(key)
    }
    fn refusals<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Refusals>> {
        (**self).refusals(paths)
    }
    fn agent_refusals<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Refusals>> {
        (**self).agent_refusals(paths)
    }
    fn deny_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        (**self).deny_changes()
    }
    fn editor_unsaved<'a>(
        &'a self,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<muninn::host::EditorTexts>> {
        (**self).editor_unsaved(root)
    }
    fn server_here<'a>(
        &'a self,
        root: &'a Path,
        path: &'a Path,
    ) -> Boxed<'a, Result<String, String>> {
        (**self).server_here(root, path)
    }
    fn server_ask<'a>(&'a self, ask: ServerAsk) -> Boxed<'a, villa::Result<ServerSaid>> {
        (**self).server_ask(ask)
    }
}
