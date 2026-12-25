//! A borrow's folder: what the record of each folder of the partition says, given to the pool's one choice
//! ([`crate::sync::choice::decide`]), and the lease that its answer names (docs/develop/sleipnir.md, "The output pool").

use forseti::disk::folder::{Folder as Record, Op, Phase};

use super::*;
use crate::sync::choice::{Decision, Folder, Place, Source, When, decide};

/// One folder of the partition, with what a lease of it needs. Its place in the list is that of its [`Folder`].
struct Candidate {
    n: u32,
    dir: PathBuf,
    id: String,
    /// The folder's `hold`, taken exclusively: no job writes in it. None: a job or a change has it, or layers read it.
    hold: Option<LockFile>,
    meta: Meta,
    /// Its merge waits: a job that waits for the folder says so on its record.
    merge_waiting: bool,
    /// The closed layer of each source of the folder (empty: the folder's own files), in the order of the sources.
    layers: Vec<String>,
}

impl Candidate {
    /// The folder as a lease's, by the rule PICK; LOCK holds it (or its seed) for the lease's life.
    fn picked(self, hold: LockFile, pick: Pick) -> Picked {
        Picked {
            n: self.n,
            dir: self.dir,
            hold,
            meta: self.meta,
            pick,
            seed: None,
            layer: None,
            plain: false,
        }
    }

    /// The exclusive `hold` of a folder that takes a job in place.
    fn take_hold(&mut self) -> Result<LockFile, BorrowError> {
        self.hold.take().ok_or_else(|| {
            villa::Error::internal(format!("{}: chosen, and no lock of it", self.id)).into()
        })
    }
}

impl Pool {
    /// How far a folder with META is from a job on TREE: the files of the tree whose blob the folder was built from
    /// differs (or that it never saw). None: nothing says what the folder was built from (a job did not end well).
    pub(super) fn distance(meta: &Meta, tree: &[(String, String)]) -> Option<usize> {
        let m = meta.manifest.as_ref()?;
        Some(
            tree.iter()
                .filter(|(p, blob)| m.get(p) != Some(blob))
                .count(),
        )
    }

    /// The folder to borrow in K's partition, held shared; the partition's lock is taken for the choice only. What the
    /// file system does (FACTS, [`Pool::share_facts`]) is probed by the caller before the lock, and a view's stack is mounted
    /// after it: no borrow of the partition waits for a probe's process or a mount (audit, `select`).
    pub(super) fn select(
        &self,
        b: &saman::Blocking,
        facts: crate::sync::share::Probed,
        k: &PoolSlot,
        worktree: &str,
        who: (&str, &str, LeaseKind),
        tree: &[(String, String)],
    ) -> Result<Picked, BorrowError> {
        let view = match self.choose(b, k, worktree, who, tree, (facts, facts.stack))? {
            Chosen::Folder(p) => return Ok(p),
            Chosen::View(v) => v,
        };
        // a stack that does not mount: the choice again, with no stack (the build is there when its merge ends)
        match self.mount_view(b, &self.partition(k), view) {
            Ok(p) => Ok(p),
            Err(e) => {
                annall::eline!("the output pool: no stacked view ({e:?}): the choice again");
                match self.choose(b, k, worktree, who, tree, (facts, Some(0)))? {
                    Chosen::Folder(p) => Ok(p),
                    Chosen::View(_) => Err(villa::Error::internal("a view stacked twice").into()),
                }
            }
        }
    }

    /// [`Pool::select`]'s choice under the partition's lock, by CAN (what the pool's file system does; layers stack STACK
    /// deep, none: unknown): the folder, or a view opened over a build whose merge waits, its stack still to mount. The
    /// choice itself is [`decide`], one time, over every folder of the partition as its record says.
    fn choose(
        &self,
        b: &saman::Blocking,
        k: &PoolSlot,
        worktree: &str,
        (stage, share, kind): (&str, &str, LeaseKind),
        tree: &[(String, String)],
        (can, stack): (crate::sync::share::Probed, Option<u32>),
    ) -> Result<Chosen, BorrowError> {
        let part = self.partition(k);
        eitri::fs::create_dir_all(b, &part).map_err(|e| io_err("a partition", e))?;
        let gate = eitri::open_lock(b, std::path::Path::new(&part.join("lock")), 0o600)
            .map_err(|e| io_err("its lock", e))?;
        flock(&gate, FlockOperation::LockExclusive).map_err(|e| io_err("its lock", e))?;
        let mut reg = Register::open(b, &self.root)?;
        let owner = Owner {
            stage: stage.to_string(),
            share: share.to_string(),
            worktree: worktree.to_string(),
        };
        let dirs = scratch::lendable(b, &part);
        // a pool whose file system overlays runs every job as a layer over a folder that no job writes in place, whatever
        // else reads it
        let overlay = dirs
            .first()
            .is_some_and(|d| self.way(b, can.facts, d) == Method::Overlay);
        let (mut folders, mut facts) = (vec![], vec![]);
        for dir in dirs {
            let Some(n) = number(&dir) else { continue };
            let (c, f) = self.read_folder(b, &mut reg, (n, dir), (&owner, tree), overlay, stack)?;
            folders.push(c);
            facts.push(f);
        }
        let own = facts.iter().filter(|f| f.mine).count() as u32;
        let room = own < self.max;
        match decide(kind, room, &facts) {
            Decision::Use { folder, source } => {
                // the folder whose place a copy takes when there is no room for one more: the stage's own before another
                let spare = facts
                    .iter()
                    .zip(&folders)
                    .filter(|(f, _)| f.spare())
                    .min_by_key(|(f, _)| (!f.mine, f.seq))
                    .map(|(_, c)| c.id.clone())
                    .filter(|_| kind == LeaseKind::Keep && !room);
                let mut c = folders.swap_remove(folder);
                let f = &facts[folder];
                if f.sources[source].when == When::Stack {
                    let over = (c.dir, c.n, c.layers.swap_remove(source));
                    return self.open_view(b, &mut reg, owner, over).map(Chosen::View);
                }
                if overlay {
                    let pick = if f.mine { Pick::Stage } else { Pick::New };
                    return self.layer_over(b, &mut reg, owner, c, pick);
                }
                if f.takes(kind) {
                    return in_place(c, Pick::Stage);
                }
                // this choice holds its `hold`, and no copy reads it: nobody uses the folder that goes. One rename; its
                // files go later (`guard::empty_aside`)
                if let Some(id) = spare {
                    crate::sync::guard::set_aside(b, &mut reg, &id)
                        .map_err(|e| io_err("a folder that holds nothing for the job", e))?;
                }
                self.new_folder(b, k, &mut reg, kind, Some((c, can.facts)))
            }
            Decision::Empty(Some((i, pick))) => {
                let c = folders.swap_remove(i);
                if overlay {
                    return self.layer_over(b, &mut reg, owner, c, pick);
                }
                in_place(c, pick)
            }
            Decision::Empty(None) => self.new_folder(b, k, &mut reg, kind, None),
            Decision::Wait(i) => {
                let c = folders.swap_remove(i);
                // P6 B, writers first: no new layer stacks on a folder whose merge a job waits for
                if c.merge_waiting
                    && let Err(e) = reg.folder_event(b, &c.id, None, |_| Event::WriterWaits)
                {
                    annall::eline!("the output pool: {}: the job's wait: {e}", c.id);
                }
                Err(BorrowError::Busy(WaitReason::MergeWaiting {
                    output: k.output.clone(),
                    folders: vec![c.id],
                }))
            }
            Decision::Busy => Err(BorrowError::Busy(WaitReason::OutputBusy {
                output: k.output.clone(),
            })),
        }
    }

    /// Why a job that waits for the folder with register id ID still waits: its merge, its prune or its walk is not ended,
    /// or its last job did not let it go yet (the states that [`Pool::read_folder`] reads as soon), or a file error keeps the
    /// answer. None ends the wait, and the job makes its choice again: it can use the folder, or the folder is gone or a
    /// job's.
    pub fn comes_soon(&self, b: &saman::Blocking, id: &str) -> Option<Left> {
        let rec = match Register::open(b, &self.root) {
            // with no record it is read as the choice reads it, or the two would send the job back and forth
            Ok(reg) => reg.folder(id).unwrap_or_else(Record::unrecorded),
            Err(e) => return Some(Left::unread(&e)),
        };
        match rec.phase {
            Phase::Changing(_) | Phase::Settling => Some(Left::Change),
            Phase::Shared => rec.merge_waiting().then_some(Left::Change),
            Phase::Free => {
                let dir = self.dir_of(id);
                // under the partition's lock: a choice that runs now would read this probe of `hold` as a job's
                let Some(_gate) = super::layer::partition_lock(b, &dir) else {
                    return Some(Left::Failed(super::layer::NO_LOCK.to_string()));
                };
                let hold = dir.join("hold");
                match eitri::open_lock(b, &hold, 0o600)
                    .map_err(io::Error::from)
                    .and_then(|f| try_lock(b, &f, FlockOperation::NonBlockingLockExclusive))
                {
                    Ok(true) => None,
                    Ok(false) => Some(Left::Held(hold)),
                    Err(_) if !eitri::fs::present(b, &dir) => None,
                    Err(e) => Some(Left::Failed(format!("its lock cannot be taken: {e}"))),
                }
            }
            Phase::Lent => None,
        }
    }

    /// The folder DIR (number N) as a job of WHO on TREE meets it: its facts for [`decide`], and what a lease of it needs.
    /// OVERLAY: jobs run in layers over the folders; STACK: how deep layers stack.
    fn read_folder(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        (n, dir): (u32, PathBuf),
        (who, tree): (&Owner, &[(String, String)]),
        overlay: bool,
        stack: Option<u32>,
    ) -> Result<(Candidate, Folder), BorrowError> {
        let id = self.id_of(&dir);
        let meta = self.meta_of(b, reg, &dir);
        let rec = reg.folder(&id).unwrap_or_else(Record::unrecorded);
        let unclaimed = meta.stage.is_empty();
        let mine = !unclaimed && meta.stage == who.stage;
        let same_share = !unclaimed && !who.share.is_empty() && meta.share == who.share;
        let files = |when| {
            let known = Self::distance(&meta, tree).filter(|_| mine || same_share);
            Vec::from_iter(known.map(|distance| (Source { distance, when }, String::new())))
        };
        let mut hold = None;
        let (place, sources) = match rec.phase {
            // a reboot lost its files and the guard could not move it yet: no job meets them
            _ if rec.is_lost() => (Place::Held, vec![]),
            Phase::Changing(Op::Prune) | Phase::Settling => (Place::Soon, files(When::Soon)),
            // a merge that is not ended is never lent (it resumes from its record), and a folder with a good layer closed
            // takes no new layer over its files until it is merged
            Phase::Changing(Op::Merge) => (
                Place::Soon,
                self.closed_layers(b, reg, (&dir, &rec), tree, stack),
            ),
            Phase::Shared if rec.merge_waiting() => (
                Place::Soon,
                self.closed_layers(b, reg, (&dir, &rec), tree, stack),
            ),
            // layers read its files and no job writes in them: its `hold` is nobody's
            Phase::Shared if overlay => (Place::Now, files(When::Files)),
            Phase::Shared => (Place::Held, files(When::Files)),
            Phase::Free | Phase::Lent => {
                let lock = eitri::open_lock(b, &dir.join("hold"), 0o600)
                    .map_err(|e| io_err("a folder's lock", e))?;
                if try_lock(b, &lock, FlockOperation::NonBlockingLockExclusive)
                    .map_err(|e| io_err("a folder's lock", e))?
                {
                    // a write in place needs a folder that no copy reads; a layer does not
                    let place = if overlay || copy_free(b, &dir)? {
                        Place::Now
                    } else {
                        Place::Held
                    };
                    hold = Some(lock);
                    (place, files(When::Files))
                } else if rec.phase == Phase::Free {
                    // free on record and held: the process of its ended job did not let it go yet, whatever it left in it
                    (Place::Soon, files(When::Soon))
                } else {
                    (Place::Held, vec![])
                }
            }
        };
        let (sources, layers) = sources.into_iter().unzip();
        let facts = Folder {
            mine,
            unclaimed,
            same_share,
            same_worktree: !who.worktree.is_empty() && meta.worktree == who.worktree,
            seq: reg.used_seq(&id),
            place,
            sources,
        };
        let candidate = Candidate {
            n,
            dir,
            id,
            hold,
            meta,
            merge_waiting: rec.merge_waiting(),
            layers,
        };
        Ok((candidate, facts))
    }

    /// The good closed layers of the folder at DIR (record REC, whose merge runs or waits) that a job on TREE may start
    /// from, the newest first, each with the distance of the layer's own source. A layer takes a stack while no job waits
    /// for the folder's merge and its chain is under the stack bound (the lower of what the file system mounts, PROBE, and
    /// `jobs.sizing.merge.stack-max`); past the drain mark it still does. PROBE none: the probe failed; the closed layer is
    /// itself the proof that overlays mount here, so the mount is tried. The merge takes the newest good layer and drops
    /// the others: an older one is worth a stack and never a wait. A layer that a layer at least as close is built on is
    /// left out, also where that one takes no stack: it holds less, and a job that went below a chain at its bound would
    /// keep the merge that ends the chain from starting. A layer whose source nothing says is no source.
    fn closed_layers(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        (dir, rec): (&Path, &Record),
        tree: &[(String, String)],
        probe: Option<u32>,
    ) -> Vec<(Source, String)> {
        use forseti::disk::folder::LayerState;
        let probe = probe.unwrap_or(u32::MAX);
        let good = rec
            .layers
            .iter()
            .rev()
            .filter(|l| matches!(l.state, LayerState::Closed { good: true, .. }));
        let mut out = vec![];
        // the layers seen so far: what each is built on, and how far it is
        let mut seen: Vec<(Vec<String>, usize)> = vec![];
        for (i, l) in good.enumerate() {
            let Some(distance) = Self::distance(&self.stacked_meta(b, reg, dir, &l.id), tree)
            else {
                continue;
            };
            let chain = rec.chain(&l.id);
            let when = if rec.view_stack().is_some() && self.merge.stacks(chain.len() as u32, probe)
            {
                Some(When::Stack)
            } else {
                (i == 0).then_some(When::Soon)
            };
            let built_on = seen
                .iter()
                .any(|(up, d)| *d <= distance && up.contains(&l.id));
            seen.push((chain, distance));
            if let Some(when) = when.filter(|_| !built_on) {
                out.push((Source { distance, when }, l.id.clone()));
            }
        }
        out
    }

    /// The job's layer over folder C, opened on its record.
    fn layer_over(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        owner: Owner,
        mut c: Candidate,
        pick: Pick,
    ) -> Result<Chosen, BorrowError> {
        // the folder's exclusive `hold` goes: the layer's own lock is the lease's from here on
        drop(c.hold.take());
        self.layered(b, reg, owner, (c.dir, c.n, c.meta), pick)
            .map(Chosen::Folder)
    }

    /// A new folder of K's partition for a lease of KIND, held; SEED: the folder it starts as a copy of (its files are not
    /// copied yet) and what the pool's file system does, none: it starts empty.
    fn new_folder(
        &self,
        b: &saman::Blocking,
        k: &PoolSlot,
        reg: &mut Register,
        kind: LeaseKind,
        seed: Option<(Candidate, forseti::share::ShareFacts)>,
    ) -> Result<Chosen, BorrowError> {
        // by what the file system does ([`forseti::share`]): a clone, a plain copy under the cap, or a cold folder
        let seed = seed
            .map(|(c, facts)| (self.way(b, facts, &c.dir), c))
            .filter(|(way, _)| *way != Method::Cold);
        let plain = seed.as_ref().is_some_and(|(way, _)| *way == Method::Copy);
        // the seed is read-locked (`seed`, shared) and let go of by `hold`: the copy comes after the choice, and a job that
        // writes finds the folder taken for as long as a copy reads it
        let seed = match seed {
            Some((_, c)) => {
                let lock = eitri::open_lock(b, &c.dir.join("seed"), 0o600)
                    .map_err(|e| io_err("a folder's seed lock", e))?;
                flock(&lock, FlockOperation::LockShared)
                    .map_err(|e| io_err("a folder's seed lock", e))?;
                Some(Box::new(c.picked(lock, Pick::New)))
            }
            None => None,
        };
        let part = self.partition(k);
        let used: BTreeSet<u32> = subdirs(b, &part).iter().filter_map(|d| number(d)).collect();
        // a number whose item is still registered is not taken again: the folder moved to the trash keeps its item until
        // its removal ends, and the end would drop the register entry of a new folder of that number (the audit, C10)
        let n = (1..)
            .find(|n| {
                !used.contains(n) && reg.get(&self.id_of(&part.join(format!("o{n}")))).is_none()
            })
            .unwrap_or(1);
        let dir = part.join(format!("o{n}"));
        // R1: the entry comes before the folder (`Making` for a clone of a seed): a crash between leaves an entry, never
        // a folder the register does not know
        // the maker's lock comes before the entry, and goes only when the folder's `hold` is taken: the entry is never
        // `Making` with no live claim (a restart pass of another process reads both)
        let maker = crate::sync::guard::take_lock(b, &self.root, &self.id_of(&dir), false)?;
        let seed_id = seed.as_ref().map(|s| self.id_of(&s.dir));
        self.register_dir(b, reg, k, &dir, seed_id, epoch_s())?;
        eitri::fs::create_dir_all(b, dir.join("data")).map_err(|e| io_err("a new folder", e))?;
        // the lock before the mark: the cleanup removes a marked folder that nothing holds, so a folder never has the mark
        // before its lease holds it ([`scratch::end_scratches`])
        let hold = eitri::open_lock(b, std::path::Path::new(&dir.join("hold")), 0o600)
            .map_err(|e| io_err("a folder's lock", e))?;
        flock(&hold, FlockOperation::LockShared).map_err(|e| io_err("a folder's lock", e))?;
        if kind == LeaseKind::Scratch {
            scratch::mark(b, &dir)?;
            #[cfg(test)]
            if let Some(look) = &self.on_mark {
                look(b, &dir)?;
            }
        }
        drop(maker);
        Ok(Chosen::Folder(Picked {
            n,
            dir,
            hold,
            meta: Meta::default(),
            pick: Pick::New,
            seed,
            layer: None,
            plain,
        }))
    }
}

/// Whether someone holds the folder DIR's `hold` (a job holds it shared, so the probe asks for it alone). A lock file that
/// can not be read says no: the job's next choice meets the fault and says it.
pub(super) fn held(b: &saman::Blocking, dir: &Path) -> bool {
    eitri::open_lock(b, &dir.join("hold"), 0o600)
        .ok()
        .is_some_and(|f| !try_lock(b, &f, FlockOperation::NonBlockingLockExclusive).unwrap_or(true))
}

/// Folder C taken in place, by the rule PICK: its `hold` goes from exclusive to shared, and the job's own lock joins it.
fn in_place(mut c: Candidate, pick: Pick) -> Result<Chosen, BorrowError> {
    let hold = c.take_hold()?;
    flock(&hold, FlockOperation::LockShared).map_err(|e| io_err("a folder's lock", e))?;
    Ok(Chosen::Folder(c.picked(hold, pick)))
}
