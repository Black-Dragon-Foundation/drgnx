//! The pool's reads of a folder's record, which lives in the register entry (output-folder review, 6.1): no other code
//! keeps what a folder holds. The writes are `Register::folder_event`, one call for each event of the folder's life.

use super::{Meta, Pool};
use crate::sync::register::Register;
use crate::sync::sources::{self, Source};
use forseti::PruneDecl;
use forseti::disk::folder::{Content, Event, Folder, LayerState};
use std::path::Path;

impl Pool {
    /// The folder at DIR as the register records it, and the source record it names. A built folder whose source record
    /// is missing or unreadable is unknown (`SourceLost`), and that is recorded in the same call (the condition of the
    /// manager's acceptance, 2026-12-19): never warm, never a panic. The record is read only through the register's digest.
    fn record_of(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        dir: &Path,
    ) -> (Folder, Option<Source>) {
        let id = self.id_of(dir);
        let mut folder = reg.folder(&id).unwrap_or_else(Folder::unrecorded);
        let Content::Built { source } = &folder.content else {
            return (folder, None);
        };
        if let Some(s) = sources::get(b, &self.root, source) {
            return (folder, Some(s));
        }
        if let Err(e) = reg.folder_event(b, &id, None, |_| Event::SourceLost) {
            annall::eline!("the output pool: {id}: its lost source is not recorded: {e}");
        }
        folder = reg.folder(&id).unwrap_or_else(Folder::unrecorded);
        (folder, None)
    }

    /// The record of the folder at DIR, read from the register (see [`Pool::record_of`]).
    pub fn folder_of(&self, b: &saman::Blocking, dir: &Path) -> Folder {
        match Register::open(b, &self.root) {
            Ok(mut reg) => self.record_of(b, &mut reg, dir).0,
            Err(_) => Folder::unrecorded(),
        }
    }

    /// What a choice or a borrow reads of the folder at DIR.
    pub(super) fn meta_of(&self, b: &saman::Blocking, reg: &mut Register, dir: &Path) -> Meta {
        let (f, source) = self.record_of(b, reg, dir);
        let (manifest, times) = match source {
            Some(s) => (Some(s.manifest), s.times),
            None => (None, Default::default()),
        };
        Meta {
            worktree: f.owner.worktree,
            stage: f.owner.stage,
            share: f.owner.share,
            manifest,
            times,
        }
    }

    /// What a lease stacked on the closed layer OVER of the folder at DIR reads: the folder's record, with the source of
    /// OVER (the top of the chain the lease sees) as its basis, not the folder's own older source (the manager,
    /// 2026-12-22: a writer stacked on a layer of another tree got the folder's times back and took that layer's output
    /// for current). A layer that names no source, or whose record is gone, gives no basis: every file gets mtime now.
    pub(super) fn stacked_meta(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        dir: &Path,
        over: &str,
    ) -> Meta {
        let mut meta = self.meta_of(b, reg, dir);
        let source = reg.folder(&self.id_of(dir)).and_then(|f| {
            f.layers
                .into_iter()
                .find(|l| l.id == over)
                .and_then(|l| match l.state {
                    LayerState::Closed { source, .. } => source,
                    LayerState::Open { .. } => None,
                })
        });
        (meta.manifest, meta.times) = match source.and_then(|s| sources::get(b, &self.root, &s)) {
            Some(s) => (Some(s.manifest), s.times),
            None => (None, Default::default()),
        };
        meta
    }

    /// The stage that claimed the folder with register id ID (none: no stage did), read from the register alone.
    pub(super) fn stage_of(reg: &Register, id: &str) -> String {
        reg.folder(id).map(|f| f.owner.stage).unwrap_or_default()
    }

    /// The prune rule of the output the folder with register id ID was lent for.
    pub(super) fn prune_of(reg: &Register, id: &str) -> Option<PruneDecl> {
        reg.folder(id).and_then(|f| f.trim.prune)
    }
}

#[cfg(test)]
impl Pool {
    /// What a choice reads of the folder at DIR (a test reads it like the pool does).
    pub(super) fn meta_at(&self, b: &saman::Blocking, dir: &Path) -> Meta {
        let mut reg = Register::open(b, &self.root).unwrap();
        self.meta_of(b, &mut reg, dir)
    }
}
