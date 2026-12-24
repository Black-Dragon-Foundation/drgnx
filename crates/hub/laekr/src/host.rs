//! What the streams, the undo and the git actions ask of the hub ([`Host`]).  The hub implements it on its front; these
//! services never name the front.  The hosts below give the rest (the writer, the settings, the bus, the editors, the
//! jobs).

use hattr::host::Boxed;
use runstav::wire::Error;
use std::path::Path;
use std::sync::Arc;

/// What the edit history asks of the hub.
pub trait Host: einherjar::host::Host {
    fn ref_watches(&self) -> &stjorn::refs::RefWatches;
    /// The streams service's one holder.
    fn streams(&self) -> &crate::streams::Hub;
    /// The worktrees a revert holds.
    fn reverts(&self) -> &crate::undo::revert::Reverts;
    /// The watched trees, each served once.
    fn taps(&self) -> &crate::streams::tap::Taps;
    /// The git remote commands that run.
    fn remotes(&self) -> &crate::git_actions::Remotes;
    /// EVENT with DATA to the editor of connection CONN only; false when it is gone.
    fn send_to(&self, conn: u64, event: &str, data: serde_json::Value) -> bool;
    /// The hub's disks: every store joins them, so the pressure of a disk is one state for all.
    fn disks(&self) -> urdr::disk::Disks;
    /// The open index project of ROOT, for its watch events.  Narrow: this crate does not see the search service.
    fn index_project<'a>(
        &'a self,
        root: &'a Path,
    ) -> Boxed<'a, Result<Arc<muninn::search::project::Project>, Error>>;
    /// The grammars the index parses with now, for an overlay's `check`.
    fn parser_set(&self) -> Arc<hrafn::chunk::ParserSet>;
    /// What the session KEY was sent by its reads (the seen ledger).
    fn seen<'a>(&'a self, key: String) -> Boxed<'a, villa::Result<Vec<hefill::ledger::Sent>>>;
    /// Why the text of PATH is not shown and the file not written: it is on the deny list in force. `None`: it is not.
    fn denied<'a>(&'a self, path: std::path::PathBuf) -> Boxed<'a, Option<String>>;
    /// The texts under ROOT that the user's editor holds and has not saved: `tx` does not write over them.
    fn editor_unsaved<'a>(
        &'a self,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<muninn::host::EditorTexts>>;
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn ref_watches(&self) -> &stjorn::refs::RefWatches {
        (**self).ref_watches()
    }
    fn streams(&self) -> &crate::streams::Hub {
        (**self).streams()
    }
    fn reverts(&self) -> &crate::undo::revert::Reverts {
        (**self).reverts()
    }
    fn taps(&self) -> &crate::streams::tap::Taps {
        (**self).taps()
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
    fn index_project<'a>(
        &'a self,
        root: &'a Path,
    ) -> Boxed<'a, Result<Arc<muninn::search::project::Project>, Error>> {
        (**self).index_project(root)
    }
    fn parser_set(&self) -> Arc<hrafn::chunk::ParserSet> {
        (**self).parser_set()
    }
    fn seen<'a>(&'a self, key: String) -> Boxed<'a, villa::Result<Vec<hefill::ledger::Sent>>> {
        (**self).seen(key)
    }
    fn denied<'a>(&'a self, path: std::path::PathBuf) -> Boxed<'a, Option<String>> {
        (**self).denied(path)
    }
    fn editor_unsaved<'a>(
        &'a self,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<muninn::host::EditorTexts>> {
        (**self).editor_unsaved(root)
    }
}
