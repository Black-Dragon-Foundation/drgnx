//! What the language servers need from the hub (docs/develop/hub.md, "Crates of the hub"). The front implements it.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::watch;

/// A port's future: owned, sent across threads.
pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The sandbox of this machine: what a server runs in.
pub struct Sandboxing {
    pub sandbox: gleipnir::Sandbox,
    pub context: gleipnir::Context,
}

/// The memory of this machine, in MiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    pub free: u64,
}

pub trait Host: hattr::host::Base + 'static {
    /// The sandbox, or why this machine has none. A server never runs without it.
    fn sandbox(&self) -> Boxed<'_, Result<Arc<Sandboxing>, String>>;
    /// Whether the user trusts the folder ROOT.
    fn trusted<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool>;
    /// Why the user keeps each of PATHS out, in their order (none: it may be read). An error: the deny list is broken.
    fn refusals<'a>(&'a self, paths: Vec<PathBuf>)
    -> Boxed<'a, villa::Result<Vec<Option<String>>>>;
    /// Why each of PATHS is not to be written by a change of more than one file in the project ROOT: it is outside the
    /// project, or generated, or ignored (none: it may be written).
    fn unwritable<'a>(
        &'a self,
        root: &'a Path,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<Option<String>>>>;
    /// Changes of the deny list.
    fn deny_changes(&self) -> Option<watch::Receiver<u64>>;
    fn memory(&self) -> Boxed<'_, Memory>;
    /// The folder that the server ID of ROOT may write, made when it is not there.
    fn server_dir<'a>(&'a self, root: &'a Path, id: &'a str) -> Boxed<'a, villa::Result<PathBuf>>;
    /// The snapshot of the languages that the hub's parser set has now: the servers that they name.
    fn languages(&self) -> Arc<skald::builtin::Languages>;
    /// The user's home folder: what a pack's `read` starts at.
    fn home(&self) -> Option<PathBuf>;
    /// The texts that lie over the disk of ROOT, for the person of connection CONN: the overlay, and for a question
    /// that reads also the unsaved text. Never the unsaved text of another person.
    fn texts<'a>(
        &'a self,
        root: &'a Path,
        conn: u64,
        kind: crate::view::Kind,
    ) -> Boxed<'a, villa::Result<Texts>>;
}

/// What lies over the disk.
#[derive(Debug, Default)]
pub struct Texts {
    pub texts: std::collections::BTreeMap<PathBuf, String>,
    /// The files whose text in the editor is not known: a question about one of them has no answer.
    pub unknown: Vec<PathBuf>,
}
