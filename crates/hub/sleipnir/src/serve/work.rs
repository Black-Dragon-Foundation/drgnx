//! What `serve`'s calls work with off the loop (serve frame loop design, item 2): a [`Ctx`] holds the parts of a `serve`
//! that never change while it runs (its config, the machine, its limits at the call, its bundle), and a
//! call takes a copy with the owned inputs it needs. The machine and file work of an attempt is here: its checkout, its
//! output folders, its result, its kill and what it gives back.

use super::attempts::{self, LOG, Meta};
use super::calls::AttemptKey;
use super::disk_line::LayerEnd;
use super::platform::{self, Platform};
use super::{BASE, CheckedOut, Config, OUTPUTS_MAX, PATCH_MAX, PoolLent, SyncIn, note, now_s};
use crate::linux::jobexec;
use crate::linux::result::ResultJson;
use crate::proto::{JobRef, Sha256};
use crate::sync::blobs::Store;
use crate::sync::mirror::Mirror;
use crate::sync::outputs;
use crate::sync::slot::{self, Overlay, SlotFamily};
use forseti::{JobId, Kind, Limits, RunningJob, Verdict};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

/// A copy of what a call of `serve` reads of it: its config, the machine, the limits at the call and
/// the bundle it runs from. None of it is state an attempt changes.
#[derive(Clone)]
pub(super) struct Ctx {
    pub cfg: Arc<Config>,
    pub platform: Arc<dyn Platform>,
    pub limits: Limits,
    /// The machine's sizing settings at the call (the allocator's keys among them).
    pub sizing: forseti::SizingSettings,
    pub bundle: String,
}

/// Our running attempts METAS as `forseti` counts them (an admitted attempt that has not launched yet counts from its
/// admission), with CURRENT their memory in use. What a job holds is the memory the controller counted for it at its
/// start (its grant's `reserve_mib`): the old hold by peak and cold p95 is gone (allocator design 5.7).
pub(super) fn running_of(metas: &[Meta], current: impl Fn(&str) -> Option<u64>) -> Vec<RunningJob> {
    metas
        .iter()
        .map(|m| {
            let started = m.started().unwrap_or_else(|| m.admitted());
            let reserve_mib = m.grant.reserve_mib;
            RunningJob {
                id: JobId(m.r.job.clone()),
                priority: m.priority,
                started,
                reserve_mib,
                // the platform reads the attempt's own slice (its run id)
                current_mib: current(&m.r.run_id()).unwrap_or(0),
                cores: m.grant.cores,
                // a job with no history: ten minutes at its grant's cores, no memory figure (`known` is false)
                expected: m.expected.unwrap_or(forseti::Expected {
                    minutes: 10.0,
                    cpu: f64::from(m.spec.cores.min),
                    mem_p95_mib: None,
                    io_p95_mbps: None,
                }),
                restartable: m.spec.restartable,
                evicted_once: false,
                long_build: m.spec.kind == Kind::Build,
            }
        })
        .collect()
}

/// What a job that wrote its private copy gives back ([`Ctx::give_back`]): one part (`patch` or `outputs`), written
/// beside the attempt; KEPT when it is over its limit (then only named).
pub(super) struct Returned {
    pub what: &'static str,
    pub bytes: Vec<u8>,
    pub left: Vec<(String, String)>,
    pub kept: bool,
}

/// What a hello's probe found: the runner contract's missing items, this hub's attempts in the folder, the boot and
/// whether attempts outlive the link.
pub(super) struct Hello {
    pub missing: Vec<crate::proto::Missing>,
    pub found: Vec<attempts::Found>,
    /// The pool folders of the running ones ([`Ctx::lent_again`]).
    pub lent: BTreeMap<AttemptKey, PoolLent>,
    pub boot_id: String,
    pub linger: bool,
    /// The machine's one ceiling ([`Ctx::ceiling_mib`]), sent in `hello-ok`.
    pub ceiling_mib: u64,
}

/// What a look at the machine read.
pub(super) struct Sample {
    pub m: Result<forseti::MachineState, String>,
    /// Our running attempts with their memory in use now.
    pub running: Vec<RunningJob>,
    pub slots: Vec<String>,
    /// The kernel's own memory-pressure level, on a platform that has one.
    pub pressure: Option<forseti::safety::Level>,
    /// The counters of the pressure files and the jobs' figures, on a platform that reads them (the controller's look).
    pub read: Option<crate::linux::probe::PressureRead>,
    /// What the work disk has for jobs: its free space and the stop floor of the policy (none: `statvfs` failed).
    pub disk: Option<forseti::attempt::DiskRoom>,
}

/// A start's pool folder waits for its merge or its walk ([`Ctx::lend`]): the start waits for the settle's end. It names
/// the folders it waits for (the settle scheduler's demand).
pub(super) struct MergeWaits(pub Vec<String>);

/// The machine's one ceiling, MiB, for a machine of MEM_TOTAL_MIB under LIMITS (their role among them) and SIZING: the
/// one place that builds the inputs of [`forseti::ceiling::machine`].
pub(super) fn ceiling_of(
    limits: &Limits,
    sizing: &forseti::SizingSettings,
    mem_total_mib: u64,
) -> u64 {
    let s = forseti::SizingSettings {
        reserve_mib: Some(limits.reserve_user_mib),
        reserve_threads: Some(limits.reserve_user_threads),
        ..sizing.clone()
    };
    forseti::ceiling::machine(mem_total_mib, limits.floor_mib, limits.role, &s)
}

impl Ctx {
    /// The machine's one ceiling, MiB ([`forseti::ceiling::machine`]): what its memory, its floor, its role's largest
    /// reserve and `max-job-mib` give. It is read from the machine and the settings, never from what is free now. 0: the
    /// machine could not be read.
    pub(super) fn ceiling_mib(&self, b: &saman::Blocking) -> u64 {
        let Ok(m) = self.platform.machine(b, now_s(), &self.limits) else {
            return 0;
        };
        ceiling_of(&self.limits, &self.sizing, m.mem_total_mib)
    }

    /// The limits and the ceiling for ROLE under SIZING, read from the machine: the platform's limits for the role, the
    /// reserves, the IO limit, and what a light runner's hub switches set (they stay over a change of role).
    pub(super) fn limits_for(
        &self,
        b: &saman::Blocking,
        role: forseti::MachineRole,
        sizing: &forseti::SizingSettings,
    ) -> villa::Result<(Limits, u64)> {
        let mut base = self.platform.limits(b, role);
        if self.cfg.light {
            base = base.light_runner();
        }
        let mut next = self.cfg.limits(base, sizing)?;
        if self.cfg.light {
            next.no_jobs_on_battery = self.limits.no_jobs_on_battery;
            next.heavy_until = self.limits.heavy_until;
        }
        let ceiling = match self.platform.machine(b, now_s(), &next) {
            Ok(m) => ceiling_of(&next, sizing, m.mem_total_mib),
            Err(_) => 0,
        };
        Ok((next, ceiling))
    }

    /// A job's guard, MiB: the machine's ceiling less the runaway margin, the `MemoryMax` of its slice and the memory of its
    /// container ([`super::pool::job_limits`]). A machine that cannot be read gives the job's own grant: no job runs unguarded.
    pub(super) fn guard_mib(&self, b: &saman::Blocking, grant_mib: u64) -> u64 {
        match self.ceiling_mib(b) {
            0 => grant_mib,
            c => c
                .saturating_sub(self.sizing.runaway_margin_mib)
                .max(grant_mib),
        }
    }

    /// The machine as a `ready` reads it, with STARTED our started attempts' records.
    pub(super) fn sample(&self, b: &saman::Blocking, started: &[Meta]) -> Sample {
        let m = self
            .platform
            .machine(b, now_s(), &self.limits)
            .map_err(|e| e.to_string());
        let running = running_of(started, |id| self.platform.current_mib(b, id));
        // the disk as the room says it: the measured free space and the one floor, the policy's
        let disk = self.platform.df(b, &self.cfg.root).ok().map(|df| {
            let stop = self.disk_policy_for(b, df.total).stop_floor;
            forseti::attempt::DiskRoom {
                free_mib: df.avail >> 20,
                stop_mib: stop >> 20,
            }
        });
        Sample {
            m,
            running,
            slots: slot::present(b, &self.cfg.root),
            pressure: self.platform.pressure(),
            // read by the attempts' run ids (their slices); the read's jobs are keyed by them
            read: self
                .platform
                .pressure_read(b, &started.iter().map(|m| m.r.run_id()).collect::<Vec<_>>()),
            disk,
        }
    }

    /// This hub's attempts in the folder; one this `serve` admitted and holds (HELD) is running, launched or not.
    pub(super) fn ours(
        &self,
        b: &saman::Blocking,
        held: &BTreeSet<AttemptKey>,
    ) -> Vec<attempts::Found> {
        let held = |r: &JobRef| held.contains(&(r.job.clone(), r.attempt));
        attempts::scan_held(b, &self.cfg.root, &|u| self.platform.active(b, u), &held)
            .into_iter()
            .filter(|f| f.meta.hub_id == self.cfg.hub_id)
            .collect()
    }

    /// The pool folders of the running attempts of FOUND, taken up again from their folders ([`outputs::again`]). An
    /// attempt whose leases do not read runs on without them: its layers end as not good.
    pub(super) fn lent_again(
        &self,
        b: &saman::Blocking,
        found: &[attempts::Found],
    ) -> BTreeMap<AttemptKey, PoolLent> {
        found
            .iter()
            .filter(|f| f.state == crate::proto::AttemptState::Running)
            .filter_map(|f| {
                let lent = outputs::again::take_up(b, &self.cfg.root, &f.dir);
                match lent {
                    Ok(lent) => Some(((f.meta.r.job.clone(), f.meta.r.attempt), lent?)),
                    Err(e) => {
                        annall::eline!("sleipnir serve: {}: its leases: {e}", f.meta.r.job);
                        None
                    }
                }
            })
            .collect()
    }

    /// Writes REASON in DIR, then kills the command of the attempt with run id ID: job-exec sees it end and writes the
    /// verdict the reason names.
    pub(super) fn kill(&self, b: &saman::Blocking, dir: &Path, id: &str, reason: &str) {
        if let Err(e) = jobexec::kill_reason(b, dir, reason) {
            annall::eline!("sleipnir serve: the kill reason of {id}: {e}");
        }
        if let Err(e) = self.platform.kill(b, dir, id) {
            annall::eline!("sleipnir serve: {e}");
        }
    }

    /// Leases an instance of the attempt's slot family at its synced inputs S (`slot::lease`: the same tree's, the
    /// worktree's own, a new one under the limit, else a free one; never one a job of any `serve` reads at others):
    /// the source it runs on (the slot itself, read-only, or a private copy of it in DIR for a job that writes the
    /// tree), the instance's id, for a job that reads the slot its read lock, which this `serve` keeps until the
    /// attempt ends (its job-exec takes its own: `slot::hold_for_job`, named in DIR), and the read-only git dir of a
    /// `git = "ro"` job.
    pub(super) fn checkout(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        meta: &Meta,
        s: &SyncIn,
    ) -> Result<CheckedOut, String> {
        let root = &self.cfg.root;
        let key = SlotFamily::of(&meta.spec);
        let sync_err = |e: crate::sync::SyncError| format!("the checkout: {e}");
        let m = Mirror::ensure(b, root, &s.repo).map_err(sync_err)?;
        crate::sync::mirror::used(b, root, &s.repo);
        let store = Store::open(b, root).map_err(|e| format!("the blob store: {e}"))?;
        let overlay = Overlay {
            entries: &s.manifest,
            extras: &[],
            blobs: &store,
        };
        let worktree = Some(meta.spec.tree.as_path()).filter(|t| !t.as_os_str().is_empty());
        let lease = slot::lease(
            b,
            root,
            &key,
            &meta.input_key,
            worktree,
            self.slot_limit(b),
            |p| slot::update(b, p, &m.git_dir, &s.commit, &overlay),
        )
        .map_err(sync_err)?
        .ok_or("the checkout: every slot of its family is in use by jobs at other inputs")?;
        let (p, held, id) = (lease.paths, lease.held, key.instance_id(lease.n));
        // a traced job is recorded only when the slot holds the files the hub keyed; a mismatch never stops the job
        let no_trace =
            crate::sync::listing::check(b, &p, meta.spec.derived.listing_digest.as_deref())
                .unwrap_or(Some(forseti::recorded::NoTraceReason::ListingMismatch));
        // the files the job reads, for the output pool's manifests
        let tree = if outputs::pooled(&meta.spec.derived, meta.spec.trust) {
            slot::tree_blobs(b, &p).map_err(sync_err)?
        } else {
            vec![]
        };
        let git_ro = if meta.spec.derived.git_ro {
            let git = dir.join("git");
            let mut made = slot::git_ro(b, &git, &p, &m.git_dir, &s.commit).map_err(sync_err)?;
            // such a job sees the objects through an overlay, whose lower folder may not change while it is mounted
            if meta
                .spec
                .features
                .iter()
                .any(|f| f == crate::linux::podman::Feature::NestedContainers.name())
            {
                made.objects = m
                    .fixed_objects(b, &dir.join("git-objects"))
                    .map_err(sync_err)?;
            }
            Some(made)
        } else {
            None
        };
        if meta.spec.writes_tree {
            let copy = dir.join("tree");
            slot::private_copy(b, &p, &copy).map_err(sync_err)?;
            // what the job's changes are read against at its end: the slot as it is now, which another attempt may
            // move meanwhile (a reflink where the file system has them)
            if !meta.spec.writes.is_empty() {
                slot::private_copy(b, &p, &dir.join(BASE)).map_err(sync_err)?;
            }
            // it reads its own copies from here on: the slot may move
            return Ok(CheckedOut {
                src: copy,
                slot: id,
                held: None,
                git_ro,
                tree,
                no_trace,
            });
        }
        // a pooled output whose tool trusts mtimes sets the source's mtimes against its own folder: the slot is shared by
        // the jobs of one tree, whose folders disagree, so such a job reads its own clone (a reflink where there are any)
        if outputs::needs_own_source(&meta.spec.derived, meta.spec.trust) {
            let copy = dir.join("tree");
            slot::private_copy(b, &p, &copy).map_err(sync_err)?;
            return Ok(CheckedOut {
                src: copy,
                slot: id,
                held: None,
                git_ro,
                tree,
                no_trace,
            });
        }
        slot::write_job_hold(b, dir, &p, &meta.input_key)
            .map_err(|e| format!("the checkout: {}: {e}", slot::JOB_HOLD))?;
        Ok(CheckedOut {
            src: p.slot,
            slot: id,
            held: Some(held),
            git_ro,
            tree,
            no_trace,
        })
    }

    /// The output pool of this runner, with the disk policy's numbers (`max-folders`, `share-copy-cap`) and the settle
    /// scheduler's stack bound (`jobs.sizing.merge`).
    pub(super) fn pool(&self, b: &saman::Blocking) -> Option<outputs::Pool> {
        let (max, copy_cap) = platform::pool_limits(&self.disk_policy(b));
        match outputs::Pool::open(b, &self.cfg.root, max) {
            Ok(p) => Some(
                p.with_copy_cap(copy_cap)
                    .with_merge(self.sizing.merge.settings.clone()),
            ),
            Err(e) => {
                annall::eline!("sleipnir serve: the output pool: {e}");
                None
            }
        }
    }

    /// The attempt's output folders: a mountpoint in SRC for each output the tool reaches through a mount, and, for
    /// pooled outputs, a folder borrowed from the pool for each (all or none), named in DIR for its job-exec to hold.
    /// None when nothing is pooled, or when every folder of one is held: the job then builds in folders of its own
    /// (the hub's wait for a busy pool is the offer's, [`Ctx::outputs_busy`]). [`MergeWaits`] when a folder it would
    /// take waits for its merge or its walk: nothing is lent and no fact is recorded, and the start waits for the
    /// settle's end (it never builds in a folder of its own for a folder that is free in seconds).
    pub(super) fn lend(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        meta: &Meta,
        src: &Path,
        tree: Vec<(String, String)>,
    ) -> Result<Option<PoolLent>, MergeWaits> {
        // a stage in its own layer gets its mountpoints there (the runtime makes them in the layer); only a private
        // copy, mounted as it is, needs them in the source
        for d in &meta.spec.derived.outputs {
            if meta.spec.writes_tree {
                let at = forseti::outputs::contract(&meta.spec.cwd, d).inside;
                note(
                    "an output's mountpoint",
                    eitri::fs::create_dir_all(b, src.join(at.trim_start_matches("/work/"))),
                );
            }
        }
        if let Some(reason) = outputs::not_pooled(&meta.spec.derived, meta.spec.trust) {
            self.record_lend(b, dir, meta, &outputs::Lend::NotPooled { reason });
            return Ok(None);
        }
        let Some(mut pool) = self.pool(b) else {
            let fact = outputs::Lend::Private {
                reason: outputs::Private::PoolOpen,
            };
            self.record_lend(b, dir, meta, &fact);
            return Ok(None);
        };
        // the keys the admission asked ([`outputs::keys_of`]): the same folders, never a key of the checkout's own read
        let wants = outputs::keys_of(&meta.spec);
        let worktree = meta.spec.tree.display().to_string();
        let share = &meta.spec.derived.outputs_share;
        let kind = outputs::LeaseKind::from(meta.spec.derived.outputs_mode);
        match pool.borrow_all_as(
            b,
            &wants,
            src,
            (&worktree, &meta.spec.name, share),
            kind,
            &tree,
        ) {
            Ok(leases) => {
                note("the pool's hold file", outputs::write_hold(b, dir, &leases));
                self.record_lend(b, dir, meta, &outputs::Lend::of(&leases));
                let lent = PoolLent {
                    leases,
                    worktree,
                    tree,
                };
                note(
                    "the pool's lease file",
                    outputs::again::write(b, dir, &lent),
                );
                Ok(Some(lent))
            }
            Err(outputs::BorrowError::Busy(forseti::WaitReason::MergeWaiting {
                output,
                folders,
            })) => {
                annall::eline!(
                    "sleipnir serve: {}: the folder of its `{output}` output waits for its settle: the start waits",
                    meta.r.job
                );
                Err(MergeWaits(folders))
            }
            Err(e) => {
                let reason = outputs::Private::of(&e);
                annall::eline!(
                    "sleipnir serve: {}: no pool folder ({reason:?}: {e:?}): its outputs are folders of its own",
                    meta.r.job
                );
                self.record_lend(b, dir, meta, &outputs::Lend::Private { reason });
                Ok(None)
            }
        }
    }

    /// What the runner did for the attempt's outputs, kept in its folder (its restart story: the folder is the memory)
    /// and logged with the attempt's folders, so a cold build always has its reason ([`outputs::Lend`]).
    fn record_lend(&self, b: &saman::Blocking, dir: &Path, meta: &Meta, fact: &outputs::Lend) {
        annall::eline!(
            "sleipnir serve: {}.{}: outputs: {}",
            meta.r.job,
            meta.r.attempt,
            serde_json::to_string(fact).unwrap_or_default()
        );
        note(
            "the attempt's lend fact",
            eitri::replace_file(
                b,
                std::path::Path::new(&dir.join(outputs::LEND_FILE)),
                AsRef::<[u8]>::as_ref(&serde_json::to_vec(fact).unwrap_or_default()),
            ),
        );
    }

    /// The attempt ended with RESULT: a pass or a red leaves its folders' manifests as built; any other end leaves them
    /// unknown (the next borrow touches them whole). A pass also removes from each folder the units its job did not use
    /// ([`outputs::Pool::prune_unused`]); the result is the bytes that freed, by output name. LAYERS gets each layer it ran
    /// in, sized before its close, for the attempt's disk line.
    pub(super) fn release_pool(
        &self,
        b: &saman::Blocking,
        p: PoolLent,
        result: &serde_json::Value,
        layers: &mut Vec<LayerEnd>,
    ) -> outputs::Released {
        let Some(mut pool) = self.pool(b) else {
            return outputs::Released::default();
        };
        // a scratch view goes at any end: nothing of it stays and no folder is counted used
        let (views, leases): (Vec<_>, Vec<_>) = p
            .leases
            .into_iter()
            .partition(|l| l.kind == outputs::LeaseKind::Scratch);
        for l in views {
            layers.extend(LayerEnd::of(b, &l));
            note("the output pool's scratch", pool.release_scratch(b, l));
        }
        // any other end keeps the folder as the job left it, its manifest unknown, and counts it used by its stage
        if !matches!(result["verdict"].as_str(), Some("Pass" | "Red")) {
            let mut out = outputs::Released::default();
            for l in leases {
                if l.layer.is_some() {
                    layers.extend(LayerEnd::of(b, &l));
                    let output = l.output.clone();
                    match pool.release_layer(b, l, &[], (false, None)) {
                        Ok(end) => out.ends.push((output, end)),
                        Err(e) => note("the output pool's layer", Err::<(), _>(&e)),
                    }
                    continue;
                }
                let id = l.id.clone();
                note(
                    "the output pool",
                    pool.release_unfinished(b, l, &p.worktree),
                );
                // its walk is owed, and runs after the result is sent
                note("the output pool's walk", pool.owe_writable(b, &id));
            }
            return out;
        }
        let cost = super::disk::job_cost(result);
        let passed = result["verdict"].as_str() == Some("Pass");
        let mut out = outputs::Released::default();
        for l in leases {
            // a job that ran in a layer over a folder: closed (the settle after the result merges it) or dropped, and the
            // attempt's fact says which
            if l.layer.is_some() {
                let output = l.output.clone();
                let size = LayerEnd::of(b, &l);
                match pool.release_layer(b, l, &p.tree, (true, cost)) {
                    Ok(end) => {
                        let kept = end == outputs::End::Closed { good: true };
                        layers.extend(size.map(|s| LayerEnd { kept, ..s }));
                        out.ends.push((output, end));
                    }
                    Err(e) => note("the output pool's layer", Err::<(), _>(&e)),
                }
                continue;
            }
            let (output, id) = (l.output.clone(), l.id.clone());
            // the folder is free in the register first; a pass then prunes it (a change of a free folder)
            let released = if passed {
                pool.release_pruned(b, l, &p.worktree, &p.tree, cost)
            } else {
                pool.release_with(b, l, &p.worktree, &p.tree, cost)
                    .map(|built| (built, Ok(0)))
            };
            match released {
                Ok((built, pruned)) => {
                    note("the output pool's walk", pool.owe_writable(b, &id));
                    match pruned {
                        Ok(0) => {}
                        Ok(bytes) => {
                            annall::eline!(
                                "sleipnir serve: {id}: freed {bytes} bytes of units the job did not use"
                            );
                            out.pruned.push((output.clone(), bytes));
                        }
                        Err(e) => note("the output pool's unused units", Err::<(), _>(&e)),
                    }
                    // the job wrote nothing in the folder: the fact says so, the next borrow is cold
                    if !built {
                        out.unbuilt.push(output);
                    }
                }
                Err(e) => note("the output pool", Err::<(), _>(&e)),
            }
        }
        out
    }

    /// One look of the settle (docs/develop/sleipnir.md, "The settle scheduler"): the walks the released folders owe
    /// ([`outputs::Pool::settle_writable`]: each gives its files their write bits, `outputs-writable` with its seconds),
    /// then the scheduler's facts of the folders ([`outputs::Pool::settle_facts`]; RUNNING: the merge calls in flight).
    pub(super) fn settle_look(
        &self,
        b: &saman::Blocking,
        running: &BTreeMap<String, bool>,
    ) -> super::merges::Look {
        use forseti::phase_row::name;
        self.pool(b)
            .map_or_else(super::merges::Look::default, |mut pool| {
                let walks = pool
                    .settle_writable(b)
                    .into_iter()
                    .map(|(id, secs)| (name::OUTPUTS_WRITABLE, id, secs))
                    .collect();
                let (folders, stack_probe, undurable) = pool.settle_facts(b, running);
                super::merges::Look {
                    walks,
                    folders,
                    stack_probe,
                    undurable,
                }
            })
    }

    /// The end of folder ID's layers, one merge call ([`outputs::Pool::merge_folder`]): STOP, set by the scheduler's
    /// `yield`, ends it between two entries. None: nothing to end, or no pool.
    pub(super) fn merge_one(
        &self,
        b: &saman::Blocking,
        id: &str,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Option<(outputs::Finish, forseti::settle::Tally)> {
        let mut pool = self.pool(b)?;
        pool.merge_folder(b, id, &|| stop.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// One sync of the runner folder's file system, then each pool folder's record takes it (the reboot rule,
    /// [`outputs::durable::sync_durable`]): how many records it marked, and the sync's seconds.
    pub(super) fn sync_durable(&self, b: &saman::Blocking) -> villa::Result<(usize, f64)> {
        outputs::durable::sync_durable(b, &self.cfg.root)
    }

    /// The files of the output pool's finished layers removed ([`outputs::Pool::remove_gone`]); how many layers.
    pub(super) fn remove_gone(&self, b: &saman::Blocking) -> usize {
        self.pool(b).map_or(0, |mut pool| pool.remove_gone(b))
    }

    /// The output a pooled job of SPEC would wait on: every folder of its partition is held and no new one may be
    /// made. Every output is asked by the key its launch borrows ([`outputs::keys_of`]: an output tied to lock files by
    /// the blob ids that come with the job).
    pub(super) fn outputs_busy(
        &self,
        b: &saman::Blocking,
        spec: &forseti::JobSpec,
    ) -> Option<forseti::WaitReason> {
        if !outputs::pooled(&spec.derived, spec.trust) {
            return None;
        }
        // a pool or a record it can not read is said so, never read as free (the borrow would meet the fault later)
        let unreadable = || {
            spec.derived
                .outputs
                .first()
                .map(|d| forseti::WaitReason::OutputsUnreadable {
                    output: d.name.clone(),
                })
        };
        let Some(pool) = self.pool(b) else {
            return unreadable();
        };
        // a scratch view takes no folder of its own: it waits only while a folder of its share waits for its merge or its
        // walk, which would leave it without the build it follows (the settle's end reads the offers again)
        if spec.derived.outputs_mode == forseti::OutputsMode::Scratch {
            let share = &spec.derived.outputs_share;
            return outputs::keys_of(spec)
                .into_iter()
                .map(|(k, d)| (pool.view_waits_on(b, &k, share), d))
                .find(|(folders, _)| !folders.is_empty())
                .map(|(folders, d)| forseti::WaitReason::MergeWaiting {
                    output: d.name,
                    folders,
                });
        }
        // a stage that names no share is its own share, as at the borrow
        let share = match spec.derived.outputs_share.as_str() {
            "" => spec.name.as_str(),
            s => s,
        };
        let mut found = None;
        for (key, d) in outputs::keys_of(spec) {
            match pool.busy(b, &key, &spec.name, share) {
                Ok(false) => {}
                Ok(true) => {
                    found = Some((d, key));
                    break;
                }
                Err(e) => {
                    annall::eline!("sleipnir serve: the output pool's record: {e}");
                    return Some(forseti::WaitReason::OutputsUnreadable { output: d.name });
                }
            }
        }
        let (d, key) = found?;
        let output = d.name;
        let folders = pool.merge_waits_on(b, &key, share);
        Some(if folders.is_empty() {
            forseti::WaitReason::OutputBusy { output }
        } else {
            forseti::WaitReason::MergeWaiting { output, folders }
        })
    }

    /// Ends an attempt that couldn't start: `infra: REASON` (setup, or the pack's refusal), WHY in its log.
    pub(super) fn setup_failed(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        meta: &Meta,
        why: &str,
        reason: &str,
    ) {
        annall::eline!("sleipnir serve: {}: {why}", meta.r.job);
        note(
            "attempt log",
            eitri::open_append(b, std::path::Path::new(&dir.join(LOG)), Some(0o644))
                .map_err(io::Error::from)
                .and_then(|mut f| writeln!(f, "sleipnir serve: the attempt can't start: {why}")),
        );
        self.write_result(b, dir, meta, Verdict::Infra(reason.into()));
    }

    pub(super) fn write_result(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        meta: &Meta,
        verdict: Verdict,
    ) {
        let infra = match &verdict {
            Verdict::Infra(why) => Some(format!("infra: {why}")),
            _ => None,
        };
        let r = ResultJson {
            verdict,
            step: None,
            infra,
            counts: Default::default(),
            rows: vec![],
            failing: vec![],
            machine: self.cfg.name.clone(),
            grant: meta.grant,
            wall_s: 0.0,
            cpu_s: 0.0,
            mem_peak_mib: 0,
            peak_with_cache_mib: 0,
            io_mib: 0,
            written_mib: 0,
            mem_overshoot_mib: None,
            peaks: vec![],
            cache: None,
            recorded: None,
            phases: vec![],
            disturbed: false,
            log: dir.join(LOG).display().to_string(),
        };
        if let Err(e) = r.write(b, dir) {
            annall::eline!("sleipnir serve: {}'s result: {e}", meta.r.job);
        }
    }

    /// What the attempt in DIR of a job (SPEC) that wrote its private copy gives back, before its `finished`: its
    /// changes to SPEC's `writes` as a patch, and its `outputs` and `reports/` as an archive (`sync::returned`), each
    /// written beside the attempt (`returned.patch`, `returned.tar`, for a `fetch`); one over its limit is only named
    /// (`kept`). Nothing for a job that writes nothing.
    pub(super) fn give_back(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        spec: &forseti::JobSpec,
    ) -> Vec<Returned> {
        use crate::sync::returned;
        if !spec.writes_tree {
            return vec![];
        }
        let copy = dir.join("tree");
        let unread = |e: io::Error| {
            (
                Vec::new(),
                vec![(String::new(), format!("could not be read: {e}"))],
            )
        };
        let mut parts = Vec::new();
        if !spec.writes.is_empty() {
            let c = returned::changes(b, &dir.join(BASE), &copy, &spec.writes)
                .map_or_else(unread, |c| (c.patch, c.left));
            parts.push(("patch", "returned.patch", PATCH_MAX, c));
        }
        let o = returned::outputs(b, &copy, &spec.outputs).map_or_else(unread, |o| (o.tar, o.left));
        parts.push(("outputs", "returned.tar", OUTPUTS_MAX, o));
        parts
            .into_iter()
            .map(|(what, file, max, (bytes, left))| {
                if let Err(e) = eitri::replace_file(
                    b,
                    std::path::Path::new(&dir.join(file)),
                    AsRef::<[u8]>::as_ref(&bytes),
                ) {
                    annall::eline!("sleipnir serve: {}: {e}", dir.join(file).display());
                }
                let kept = bytes.len() as u64 > max;
                Returned {
                    what,
                    bytes,
                    left,
                    kept,
                }
            })
            .collect()
    }
}

/// The sha256 of a returned part, as its frames name it.
pub(super) fn sha_of(bytes: &[u8]) -> Sha256 {
    Sha256(crate::sync::sha256(bytes))
}
