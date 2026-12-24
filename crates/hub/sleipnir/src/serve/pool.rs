//! The pool: the jobserver and the one writer of every cgroup property.
//!
//! - **The jobserver**, one fifo per job (`<root>/jobserver/<job>/pool`), sized together from the controller's token total
//!   (the allocator design, 5.3.4). Memory is the controller's start rule alone: no memory term sizes the tokens.
//!   - **One owner, one writer.** What `serve` keeps of a job that takes part is one [`Entry`] in `Serve::pool_jobs`, made
//!     at its admission and dropped at its end (with its folder). The loop is its only writer; the fifo and its count file
//!     are written on the control class, one size at a time.
//!   - **Tokens, not caps.** On every look, after the controller's step, [`forseti::alloc::share`] says how many
//!     processes each job may run out of the controller's token total (the allocator design, 5.3.4: the free cores):
//!     work-conserving, each job's measured parallelism first (its first share, not a limit), then the rest evenly,
//!     ordered by priority, dependents and gain; a frozen job holds no token. A job's
//!     memory cap is a fixed guard ([`job_limits`]) that no sizing raises or lowers.
//!   - **Per job, so the count is known.** One shared fifo cannot say who holds a token and cannot steer one to the job
//!     that finishes the check soonest; a fifo per job can: `serve` wrote its tokens.
//! - **The one cgroup writer.** The property names (`MemoryMax`, `CPUWeight`, ...) are written in this file and nowhere else
//!   (a source scan in `tests/one_writer.rs` holds that). A change is an [`Order`]; [`Serve::pool_write`] runs it on the
//!   control class, off the event loop, and says a failure. The start limits of a job ([`job_limits`]) are applied by the
//!   platform before the job starts, from this file's list, so a job never runs unguarded.

use super::*;
use crate::linux::jobserver::Pool;
use std::sync::{Arc, Mutex};

/// A cgroup the pool writes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unit {
    /// The runner's own slice (`<root>.slice`): everything of ours.
    Root,
    /// The jobs' slice (`<root>-work.slice`).
    Work,
    /// A slice by its name (a job's).
    Named(String),
}

/// Properties to set: the systemd name and its value.
pub type Props = Vec<(&'static str, String)>;

/// One change of a cgroup property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Order {
    /// The work slice's `MemoryMax`: the machine's ceiling, MiB; and its `MemoryLow` 0.
    WorkMax { mib: u64 },
    /// The runner slice's CPU and IO weights, and its `MemoryLow` 0.
    RunnerWeights { cpu: u32, io: u32 },
    /// The controller's slow of a job (the allocator design, 5.3.5): its CPU weight at 1, and no limit on its memory (a
    /// limit at its use makes the kernel take its page cache back again and again, and that stall is what the controller
    /// reads as pressure).
    JobSlow { slice: String },
    /// A job's CPU and IO weights by its priority: at a change of the priority, and at the end of a slow. `MemoryHigh` goes
    /// off with them, which an older `serve` set.
    JobWeights {
        slice: String,
        priority: forseti::Priority,
    },
}

impl Order {
    /// The cgroup and the properties of this order.
    /// The runner's two slices get `MemoryLow` 0 with their first write, so a drop-in that an older runner or a hand
    /// left (`MemoryLow=infinity`) protects nothing (the allocator design 5.4: no `memory.low`; L3 of the 2026-12-21
    /// utilization audit).
    pub(crate) fn order(&self) -> (Unit, Props) {
        match self {
            Order::WorkMax { mib } => (
                Unit::Work,
                vec![("MemoryMax", format!("{mib}M")), ("MemoryLow", "0".into())],
            ),
            Order::RunnerWeights { cpu, io } => (
                Unit::Root,
                vec![
                    ("CPUWeight", cpu.to_string()),
                    ("IOWeight", io.to_string()),
                    ("MemoryLow", "0".into()),
                ],
            ),
            Order::JobSlow { slice } => {
                (Unit::Named(slice.clone()), vec![("CPUWeight", "1".into())])
            }
            Order::JobWeights { slice, priority } => {
                (Unit::Named(slice.clone()), job_shares(*priority))
            }
        }
    }
}

/// The CPU and the IO weight of a job of PRIORITY: a job counts at least twice as much as one of the next priority, and a
/// machine with one job gives it all, whatever its weight. The top is 100: over it systemd no longer writes an `IOWeight`
/// to BFQ one to one.
// fixed: invariant — only the ratios between two jobs count, and they are the priorities' meaning
pub(crate) fn weight_of(priority: forseti::Priority) -> u32 {
    use forseti::Priority::{P1, P2, P3, P4, P5};
    match priority {
        P1 => 100,
        P2 => 50,
        P3 => 20,
        P4 => 10,
        P5 => 5,
    }
}

/// The properties that a job's PRIORITY sets on its slice; `MemoryHigh` is off: a job never sits throttled below its limit.
fn job_shares(priority: forseti::Priority) -> Props {
    let weight = weight_of(priority).to_string();
    vec![
        ("MemoryHigh", "infinity".to_string()),
        ("CPUWeight", weight.clone()),
        ("IOWeight", weight),
    ]
}

/// A job slice's limits at its start, the whole of its guard: `MemoryMax` is MAX_MIB (the machine's ceiling less the runaway
/// margin), so a runaway job meets its own limit before the work slice's, and the kernel ends it alone. The weights are
/// those of its PRIORITY.
pub(crate) fn job_limits(max_mib: u64, priority: forseti::Priority) -> Props {
    let mut props = vec![("MemoryMax", format!("{max_mib}M"))];
    props.extend(job_shares(priority));
    props
}

/// One sizing to do: the job, its pool and the pool's turn, and the processes the job may run.
type Sizing = (String, Arc<Mutex<Option<Pool>>>, Arc<saman::Serial>, u32);

/// A job's fifo: its path (mounted in the job), the pool and the pool's turn. Each size takes the turn, takes the pool out
/// of its lock, sizes it with no lock held and puts it back ([`Pool::set_target_shared`]).
pub(super) struct Fifo {
    path: PathBuf,
    pool: Arc<Mutex<Option<Pool>>>,
    turn: Arc<saman::Serial>,
}

/// One job of the pool.
pub(super) struct Entry {
    /// The key's measured parallelism: the job's first share of the tokens (none: the machine's cores).
    pub(super) parallel: Option<f64>,
    /// Its fifo, made with its first start.
    fifo: Option<Fifo>,
    /// The processes it may run at once now: its own first and the tokens `serve` wrote to its fifo.
    tokens: u32,
}

impl Entry {
    /// A job admitted with PARALLEL.
    pub(super) fn admitted(parallel: Option<f64>) -> Entry {
        Entry {
            parallel,
            fifo: None,
            tokens: 1,
        }
    }

    /// The processes the job may run at once now.
    pub(super) fn parallelism(&self) -> u32 {
        self.tokens.max(1)
    }

    /// Where its fifo is, once made.
    pub(super) fn fifo_path(&self) -> Option<PathBuf> {
        self.fifo.as_ref().map(|f| f.path.clone())
    }
}

/// What a job's jobserver folder holds when it is gone: the folders of jobs that no longer run, and the one shared fifo
/// of the `serve` before.
fn clean(b: &saman::Blocking, root: &Path, keep: &BTreeSet<String>) {
    let Ok(entries) = eitri::fs::read_dir(b, root) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if keep.contains(&name) {
            continue;
        }
        let path = e.path();
        let gone = if eitri::fs::is_dir(b, &path) {
            eitri::fs::remove_dir_all(b, &path)
        } else {
            eitri::fs::remove_file(b, &path)
        };
        if let Err(err) = gone {
            annall::eline!("sleipnir serve: the jobserver's {}: {err}", path.display());
        }
    }
}

impl<W: Write + 'static> Serve<W> {
    /// The pool of job R's own, made on the control class for its start (ASK): its fifo is mounted in the job. Then sized
    /// by a `ready` read at once, then on every `ready` ([`Serve::pool_tick`]). A pool that can't be made is said, and
    /// the job starts without it.
    pub(super) fn pool_open(
        &mut self,
        _b: &saman::Blocking,
        r: JobRef,
        ask: launch::StartAsk,
    ) -> Next {
        let dir = self.cfg.root.join("jobserver").join(&r.job);
        let job = r.job.clone();
        self.call(
            &calls::CONTROL,
            "jobserver-open",
            None,
            move |b| Pool::open(b, &dir),
            move |s, b, done| {
                let fifo = match done.and_then(|made| made) {
                    Ok(pool) => {
                        let path = s.pool_made(&job, pool);
                        // sized by the machine as read now (a `ready`), never by a read on the loop
                        s.last_ready = Instant::now();
                        if s.ready(b) == Next::Stop {
                            return Next::Stop;
                        }
                        Some(path)
                    }
                    Err(e) => {
                        annall::eline!("sleipnir serve: {e}");
                        None
                    }
                };
                s.start_with(&r, ask, fifo)
            },
        )
    }

    /// A `serve` started again beside running jobs that take part in the jobserver takes their pools over at its hello
    /// (the event), not when a new such job starts: the jobs hold tokens of the pools a `serve` before made, and until
    /// this `serve` owns them again nothing sizes them by the budget or counts what those jobs return. Each pool is
    /// drained and made again (a `ready` then sizes it), and the folders of jobs that are gone are removed.
    pub(super) fn pool_adopt(&mut self) -> Next {
        let running: Vec<String> = self
            .live
            .values()
            .filter(|l| l.meta.started().is_some() && l.meta.spec.derived.jobserver && !l.ended())
            .map(|l| l.meta.r.job.clone())
            .collect();
        if running.is_empty() {
            return Next::Go;
        }
        let root = self.cfg.root.join("jobserver");
        let keep: BTreeSet<String> = running.iter().cloned().collect();
        self.control("jobserver-clean", move |b| clean(b, &root, &keep));
        for job in running {
            let dir = self.cfg.root.join("jobserver").join(&job);
            let next = self.call(
                &calls::CONTROL,
                "jobserver-open",
                None,
                move |b| Pool::open(b, &dir),
                move |s, b, done| match done.and_then(|made| made) {
                    Ok(pool) => {
                        s.pool_made(&job, pool);
                        s.last_ready = Instant::now();
                        s.ready(b)
                    }
                    Err(e) => {
                        annall::eline!("sleipnir serve: {e}");
                        Next::Go
                    }
                },
            );
            if next == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    /// JOB's POOL is made: its entry holds the fifo (an entry that the admission did not make, a job taken over at a
    /// restart, starts with none). The fifo's path.
    fn pool_made(&mut self, job: &str, pool: Pool) -> PathBuf {
        let path = pool.path().to_path_buf();
        let e = self
            .pool_jobs
            .entry(job.to_string())
            .or_insert_with(|| Entry::admitted(None));
        e.fifo = Some(Fifo {
            path: path.clone(),
            pool: Arc::new(Mutex::new(Some(pool))),
            turn: Arc::new(saman::Serial::new()),
        });
        e.tokens = 1;
        path
    }

    /// Sizes the pools to the controller's token total, shared by [`forseti::alloc::share`]. A fall is tokens at once
    /// (taken back as the jobs return them); a rise is tokens at once (no cap is raised for it: a job's memory is its fixed
    /// guard). The fifos' tokens and count files are written on the control class, one size at a time (the next `ready` sizes
    /// again).
    pub(super) fn pool_tick(&mut self, m: &forseti::MachineState) {
        if self.running("jobserver") {
            return;
        }
        // an entry lives from the job's admission to its end; the folder of an ended job goes with it
        let alive: BTreeSet<String> = self
            .live
            .values()
            .filter(|l| l.meta.spec.derived.jobserver && !l.ended())
            .map(|l| l.meta.r.job.clone())
            .collect();
        let gone: Vec<String> = self
            .pool_jobs
            .keys()
            .filter(|id| !alive.contains(*id))
            .cloned()
            .collect();
        for id in gone {
            if self.pool_jobs.remove(&id).is_some_and(|e| e.fifo.is_some()) {
                let dir = self.cfg.root.join("jobserver").join(&id);
                self.control("jobserver-clean", move |b| {
                    if let Err(e) = eitri::fs::remove_dir_all(b, &dir) {
                        annall::eline!("sleipnir serve: the jobserver's {}: {e}", dir.display());
                    }
                });
            }
        }
        // each job once, also with two live attempts. A job whose pool is made is in the sharing from its start under way:
        // its tokens are there when it runs
        let mine: Vec<String> = alive
            .into_iter()
            .filter(|id| self.pool_jobs.get(id).is_some_and(|e| e.fifo.is_some()))
            .collect();
        if mine.is_empty() {
            return;
        }
        let mut jobs = vec![];
        for id in &mine {
            let run = m.running.iter().find(|r| &r.id.0 == id);
            let (Some(e), Some(l)) = (self.pool_jobs.get(id), self.live_attempt(id)) else {
                continue;
            };
            jobs.push(forseti::alloc::PoolJob {
                id: id.clone(),
                priority: l.priority(),
                dependents: l.meta.spec.derived.dependents,
                // the one estimate (the allocator design 5.2): the key's wall p50 in this mode, as the controller's
                // "near its end" reads it (L2 of the 2026-12-21 old-code audit)
                remaining_s: match (l.meta.est.wall_p50_s, run) {
                    (Some(w), Some(r)) => (w - m.now.saturating_sub(r.started) as f64).max(1.0),
                    _ => 600.0,
                },
                parallel: e.parallel,
                frozen: l.control.frozen_since_ms.is_some(),
            });
        }
        // the controller's token total (5.3.4: the free cores): the one figure of how many processes the jobs may run
        // together; before its first look, the machine's cores. No memory term: memory is the start rule's alone
        let cores = self.link.tokens().unwrap_or(self.limits.cores_usable);
        let shares = forseti::alloc::share(&jobs, cores);
        // a job's memory is its guard's (a fixed cap, never raised or lowered here): the tokens are the share's
        let now: Vec<(String, u32)> = jobs
            .iter()
            .zip(&shares.tokens)
            .map(|(job, tokens)| (job.id.clone(), *tokens))
            .collect();
        // the same look counts each job's compilers: the parallelism its result records (`parallel`)
        self.pool_set(now, mine);
    }

    /// The pools of ITEMS (job, processes it may run) sized on the control class; LOOK jobs are counted at the same look
    /// (their compilers, their tokens): a change of tokens is an event of the job's result (`parallel`).
    fn pool_set(&mut self, items: Vec<(String, u32)>, look: Vec<String>) {
        let sets: Vec<Sizing> = items
            .into_iter()
            .filter_map(|(id, n)| {
                let f = self.pool_jobs.get(&id)?.fifo.as_ref()?;
                Some((id, f.pool.clone(), f.turn.clone(), n))
            })
            .collect();
        // each job's compilers are counted in its live attempt's own cgroup (its run id)
        let look: Vec<(String, String)> = look
            .into_iter()
            .filter_map(|id| {
                let run = self.live_attempt(&id)?.meta.r.run_id();
                Some((id, run))
            })
            .collect();
        let platform = self.platform.clone();
        self.call(
            &calls::CONTROL,
            "jobserver",
            None,
            move |b| {
                // the job's own first process is no token: the fifo holds the others
                let totals: Vec<(String, villa::Result<u32>)> = sets
                    .into_iter()
                    .map(|(id, pool, turn, n)| {
                        let total =
                            Pool::set_target_shared(b, &turn, &pool, n.saturating_sub(1), true);
                        (id, total)
                    })
                    .collect();
                let rustc: Vec<(String, u32)> = look
                    .into_iter()
                    .filter_map(|(id, run)| Some((id, platform.job_procs(b, &run, "rustc")?)))
                    .collect();
                (totals, rustc)
            },
            |s, _b, done| {
                let (totals, rustc) = match done {
                    Ok(x) => x,
                    Err(e) => {
                        annall::eline!("sleipnir serve: {e}");
                        return Next::Go;
                    }
                };
                for (id, total) in totals {
                    match total {
                        Ok(total) => {
                            if let Some(e) = s.pool_jobs.get_mut(&id) {
                                e.tokens = total + 1;
                            }
                        }
                        Err(e) => annall::eline!("sleipnir serve: {e}"),
                    }
                }
                let at = now_s();
                for (id, n) in rustc {
                    let Some(tokens) = s.pool_jobs.get(&id).map(Entry::parallelism) else {
                        continue;
                    };
                    for (_, l) in s.live.iter_mut().filter(|(k, _)| k.0 == id) {
                        l.parallel.look(at, tokens, n);
                    }
                }
                Next::Go
            },
        );
    }
}

impl<W: Write + 'static> Serve<W> {
    /// Carries out ORDER on the control class, off the event loop (a property write is a `systemctl` call): the one way a
    /// cgroup property changes after a job started. A failure is said; FAILED then runs on the loop (the owner of the
    /// order's state takes it back).
    pub(super) fn pool_write(
        &mut self,
        order: Order,
        failed: impl FnOnce(&mut Serve<W>) + 'static,
    ) {
        let platform = self.platform.clone();
        self.call(
            &calls::CONTROL,
            "pool-write",
            None,
            move |b| {
                let (unit, props) = order.order();
                platform.set_properties(b, &unit, &props)
            },
            move |s, _b, done| {
                if let Err(e) = done.and_then(|d| d) {
                    annall::eline!("sleipnir serve: {e}");
                    failed(s);
                }
                Next::Go
            },
        );
    }

    /// The runner slice's CPU and IO weight W (the allocator design, 5.3.6: the mode's `runner_weight`): written only
    /// when it differs from the last write; a write that fails forgets the last one, so the next asks again.
    pub(super) fn pool_runner_weight(&mut self, w: u32) {
        // no cgroups, no weights: a write would fail at every look
        if self.runner_weights == Some(w) || !self.platform.cgroups() {
            return;
        }
        self.runner_weights = Some(w);
        self.pool_write(Order::RunnerWeights { cpu: w, io: w }, |s| {
            s.runner_weights = None;
        });
    }

    /// The next step of the push that stands for the frozen attempt ID (its run id; [`super::push::Pushes`]): asks the kernel
    /// to reclaim the step's MiB (`memory.reclaim` of its container's cgroup; the allocator design, 5.3.5), on a class of its
    /// own. The end of a step starts the next one of the same ask, or asks for a look at once, which reads what it moved. A
    /// write that reclaimed less than it asked for fails: that is said, and the ask ends; the freeze stands.
    pub(super) fn pool_reclaim(&mut self, id: &str) {
        let Some((turn, mib)) = self.link.pushes.step(id) else {
            return;
        };
        let (platform, job, id) = (self.platform.clone(), id.to_string(), id.to_string());
        self.call(
            &calls::RECLAIM,
            "pool-reclaim",
            None,
            move |b| platform.reclaim(b, &job, RECLAIM_FILE, mib),
            move |s, _b, done| {
                let done = done.and_then(|d| d);
                if let Err(e) = &done {
                    annall::eline!("sleipnir serve: the reclaim of {id}: {e}");
                }
                if s.link.pushes.landed(&id, turn, done.is_ok()) {
                    s.pool_reclaim(&id);
                } else {
                    s.ready_due = true;
                }
                Next::Go
            },
        );
    }
}

/// The cgroup file of a frozen job's reclaim: the pool names it and orders the write ([`Serve::pool_reclaim`]).
pub(crate) const RECLAIM_FILE: &str = "memory.reclaim";

/// The cgroup writes of a kill, in their order: the memory limit of the job's slice goes, then every process of its
/// container ends. The pool names them, and the platform's kill writes them.
pub(crate) const KILL: crate::linux::resize::KillWrites = crate::linux::resize::KillWrites {
    free: ("memory.high", "max"),
    end: "cgroup.kill",
};
