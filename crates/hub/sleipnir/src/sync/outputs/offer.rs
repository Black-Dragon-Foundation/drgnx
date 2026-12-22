//! The pool's reads for an offer's admission (`serve`'s `outputs_busy`): whether a job would wait for a folder, and for
//! what. They take no partition lock: the control plane never waits on a disk act that holds one (desktop, 2026-12-21: a
//! 62 s merge held the lock and the runner pulled nothing for minutes). The borrow decides again under the lock.

use rustix::fs::FlockOperation;

use super::{Pool, PoolSlot, Register, comes_soon, copy_free, scratch, try_lock};

/// The pool key of each of SPEC's declared outputs, with its declaration: the one source of the keys that the admission
/// asks ([`Pool::busy`]) and that the launch borrows, so the two never name different folders (the manager's call,
/// 2026-12-21: the admission asked with no lock files and the launch with the checkout's, so a busy folder of the real key
/// went unseen and the start built a private cold folder). The lock files' blob ids come with the job
/// (`derived.lock_blobs`, from the tree the hub froze).
pub fn keys_of(spec: &forseti::JobSpec) -> Vec<(PoolSlot, forseti::OutputDecl)> {
    spec.derived
        .outputs
        .iter()
        .map(|d| (super::key_of(spec, d, &spec.derived.lock_blobs), d.clone()))
        .collect()
}

impl Pool {
    /// Whether a job of STAGE (none: no stage) and SHARE borrowing in K's partition would wait, as [`super::pick::decide`]
    /// says at the borrow: every folder it could take is held and it may not make a new one, or its share has no free
    /// folder while one of the share's folders comes soon ([`comes_soon`]). A stage may take a free folder of its own or
    /// one no stage claimed, and make a new folder while it holds fewer than `max`; a job with no stage counts the whole
    /// partition. It reads the register, which changes as a whole. A register it can not read is the error, never "free".
    pub fn busy(
        &self,
        b: &saman::Blocking,
        k: &PoolSlot,
        stage: &str,
        share: &str,
    ) -> villa::Result<bool> {
        let part = self.partition(k);
        let reg = Register::open(b, &self.root)?;
        let staged = !stage.is_empty();
        let (mut n, mut own) = (0u32, 0u32);
        // a free folder no stage claimed, a free folder of the share (a seed), a folder of the share that comes soon
        let (mut unclaimed, mut seed, mut soon) = (false, false, false);
        for dir in scratch::lendable(b, &part) {
            n += 1;
            let id = self.id_of(&dir);
            let rec = reg.folder(&id);
            let claimed_by = Pool::stage_of(&reg, &id);
            let mine = staged && claimed_by == stage;
            let of_share = staged && rec.as_ref().is_some_and(|f| f.owner.share == share);
            if mine {
                own += 1;
            }
            // a folder that merges or owes its walk is lent when that ends, and one with a good layer closed takes a layer
            // when it is merged: it is busy until then
            if rec.as_ref().is_some_and(comes_soon) {
                soon |= of_share;
                continue;
            }
            // layers read a shared folder and no job writes in it in place: its `hold` is nobody's
            let shared = rec.is_some_and(|f| f.phase == forseti::disk::folder::Phase::Shared);
            let held_not = eitri::open_lock(b, std::path::Path::new(&dir.join("hold")), 0o600)
                .ok()
                .is_some_and(|h| {
                    try_lock(b, &h, FlockOperation::NonBlockingLockExclusive).unwrap_or(true)
                });
            seed |= of_share && (shared || held_not);
            if held_not && copy_free(b, &dir).unwrap_or(true) {
                if !staged || mine {
                    return Ok(false);
                }
                unclaimed |= claimed_by.is_empty();
            }
        }
        if soon && !seed {
            return Ok(true);
        }
        let room = if staged { own < self.max } else { n < self.max };
        Ok(!(room || unclaimed))
    }

    /// Whether a job of SHARE that waits at K's partition waits for a merge or a walk: a folder there has a good layer
    /// closed and waits for its merge, or a folder of SHARE comes soon ([`comes_soon`]).
    pub fn merge_waits(&self, b: &saman::Blocking, k: &PoolSlot, share: &str) -> bool {
        !self.merge_waits_on(b, k, share).is_empty()
    }

    /// [`Pool::merge_waits`], with the ids of the folders it waits for (the settle scheduler's demand names them).
    pub fn merge_waits_on(&self, b: &saman::Blocking, k: &PoolSlot, share: &str) -> Vec<String> {
        let Ok(reg) = Register::open(b, &self.root) else {
            return vec![];
        };
        scratch::lendable(b, &self.partition(k))
            .iter()
            .map(|d| self.id_of(d))
            .filter(|id| {
                reg.folder(id).is_some_and(|f| {
                    f.merge_waiting()
                        || (!share.is_empty() && f.owner.share == share && comes_soon(&f))
                })
            })
            .collect()
    }

    /// Whether a follower of SHARE (a scratch view, which runs what its share's stage built) must wait at K's partition: a
    /// folder of that share runs its merge, owes its walk, or waits for its merge while a writer waits for it too (no view
    /// stacks on it then, P6 B). A view taken now would read the folder without the build it follows, or an older folder of
    /// the share. A folder whose merge waits with no writer waiting keeps no view waiting: the view stacks on its closed
    /// layer ([`Pool::stacked`]). The settle's end reads the offers again (an event). A view of no share follows no stage
    /// and never waits.
    pub fn view_waits(&self, b: &saman::Blocking, k: &PoolSlot, share: &str) -> bool {
        !self.view_waits_on(b, k, share).is_empty()
    }

    /// [`Pool::view_waits`], with the ids of the folders it waits for (the settle scheduler's demand names them).
    pub fn view_waits_on(&self, b: &saman::Blocking, k: &PoolSlot, share: &str) -> Vec<String> {
        use forseti::disk::folder::{Op, Phase};
        if share.is_empty() {
            return vec![];
        }
        let Ok(reg) = Register::open(b, &self.root) else {
            return vec![];
        };
        scratch::lendable(b, &self.partition(k))
            .iter()
            .map(|d| self.id_of(d))
            .filter(|id| {
                reg.folder(id).is_some_and(|f| {
                    f.owner.share == share
                        && ((f.merge_waiting() && f.writer_waits)
                            || f.phase == Phase::Changing(Op::Merge)
                            || f.phase == Phase::Settling)
                })
            })
            .collect()
    }
}
