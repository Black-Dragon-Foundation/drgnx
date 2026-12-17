//! A new pool folder that starts as a copy of a free one: its register entry, its clone and its family.
//!
//! The register knows the new folder before its clone starts (`Making`, pinned: no pass takes it), so a reconcile in the
//! window between the clone and the entry finds no `unknown` folder, and a crash in the middle leaves an item the
//! restart trashes whole ([`crate::sync::guard::restart`]). When the clone is done the entry is `Kept`, and the folder
//! and its seed are one family (they share extents: what a removal frees is counted by the family, [`forseti::disk::freed`]).
//! A copy that fails leaves no entry behind.

use super::{BorrowError, Picked, Pool, PoolSlot, io_err};
use crate::sync::register::{Change, Register};
use forseti::disk::state::{Event, ItemState};
use forseti::disk::{DiskItem, ItemKind};

/// What [`Pool::register_new`] made of a folder's entry.
pub(super) struct Registered {
    /// The folder's register id.
    pub(super) id: String,
    /// The entry is `Making`: it is new and starts as a copy of a seed.
    making: bool,
    /// The seed's register id, for a copy.
    seed: Option<String>,
}

impl Pool {
    /// The register's entry of the folder P that K's borrow took: new, it is `Making` when it starts as a copy of a seed
    /// (before its clone starts), else `Kept`; one the register knows keeps its state and numbers.
    pub(super) fn register_new(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        k: &PoolSlot,
        p: &Picked,
        now: u64,
    ) -> villa::Result<Registered> {
        // a folder under a layer is the folder that is already registered
        if p.layer.is_some() {
            return Ok(Registered {
                making: false,
                id: self.id_of(&p.dir),
                seed: None,
            });
        }
        let seed = p.seed.as_ref().map(|s| self.id_of(&s.dir));
        self.register_dir(b, reg, k, &p.dir, seed, now)
    }

    /// [`Pool::register_new`] for folder DIR that need not be made yet (rule R1: the entry comes before the folder);
    /// SEED is its seed's id.
    pub(super) fn register_dir(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        k: &PoolSlot,
        dir: &std::path::Path,
        seed: Option<String>,
        now: u64,
    ) -> villa::Result<Registered> {
        let id = self.id_of(dir);
        let rel = dir
            .strip_prefix(&self.root)
            .map_err(|_| villa::Error::refused("a pool folder outside the runner folder"))?
            .to_path_buf();
        let item = DiskItem {
            id: id.clone(),
            kind: ItemKind::Output,
            owner: k.project.clone(),
            machine: String::new(),
            bytes: 0,
            last_used: now,
            created: now,
            name: Some(k.output.clone()),
            budget_bytes: Some(self.cap),
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: k.trust,
        };
        let state = reg.transition(
            b,
            &id,
            Change::Add {
                item,
                rel,
                making: seed.is_some(),
            },
            now,
        )?;
        Ok(Registered {
            making: state == Some(ItemState::Making),
            id,
            seed,
        })
    }

    /// New folder P starts as a copy of its seed's `data` (files cloned, file times kept), and takes its record of the
    /// source it was built from: then the borrow touches only the files that differ. The folder it was copied from
    /// (`o3`); none when nothing was copied (no seed, or the file system cannot clone) and the folder is left empty. The
    /// seed's lock is let go. AT is its register entry: `Making` until the clone is done, then `Kept` in one family with
    /// its seed; a copy that fails ends with no entry.
    pub(super) fn seed_from(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        p: &mut Picked,
        at: &Registered,
    ) -> Result<Option<String>, BorrowError> {
        let now = crate::sync::register::epoch_s();
        let copied = self.copy_seed(b, p);
        if !at.making {
            return copied;
        }
        match &copied {
            Err(_) => {
                // the copy did not end: the entry that said it was being made goes, never a ghost the hub would count
                if let Err(e) = reg.transition(b, &at.id, Change::Forget, now) {
                    annall::eline!(
                        "the output pool: {}: the entry of a failed copy: {e}",
                        at.id
                    );
                }
            }
            Ok(from) => {
                if from.is_some()
                    && let Some(seed) = &at.seed
                {
                    let family = reg
                        .get(seed)
                        .and_then(|(item, _)| item.family)
                        .unwrap_or_else(|| seed.clone());
                    reg.transition(b, seed, Change::Family(family.clone()), now)?;
                    reg.transition(b, &at.id, Change::Family(family), now)?;
                }
                reg.transition(b, &at.id, Change::State(Event::Made), now)?;
            }
        }
        copied
    }

    /// The clone of [`Pool::seed_from`]: P's `data` is a copy of its seed's, and P takes the seed's record of the source.
    fn copy_seed(
        &self,
        b: &saman::Blocking,
        p: &mut Picked,
    ) -> Result<Option<String>, BorrowError> {
        let Some(from) = p.seed.take() else {
            return Ok(None);
        };
        let (src, dst) = (from.dir.join("data"), p.dir.join("data"));
        #[cfg(test)]
        if let Some(probe) = &self.on_copy {
            probe(b, &p.dir)?;
        }
        if crate::sync::slot::clone_tree(b, &src, &dst, self.reflink_only() && !p.plain).is_err() {
            // what was made is removed: an empty folder, as before
            eitri::fs::remove_dir_all(b, &dst).map_err(|e| io_err("a failed copy", e))?;
            eitri::fs::create_dir_all(b, &dst).map_err(|e| io_err("a new folder", e))?;
            return Ok(None);
        }
        p.meta.manifest = from.meta.manifest.clone();
        p.meta.times = from.meta.times.clone();
        p.meta.trim = from.meta.trim.clone();
        p.meta.share = from.meta.share.clone();
        p.meta.worktree = from.meta.worktree.clone();
        Ok(Some(format!("o{}", from.n)))
    }
}
