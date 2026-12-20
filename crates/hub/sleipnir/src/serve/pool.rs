//! The pool: the jobserver and the one writer of every cgroup property.
//!
//! - **The jobserver**, one fifo per job (`<root>/jobserver/<job>/pool`), sized together from the one budget (the runners-repair
//!   ledger, "F2 design: the allocation objective").
//!   - **One owner, one writer.** What `serve` keeps of a job that takes part is one [`Entry`] in `Serve::pool_jobs`, made
//!     at its admission and dropped at its end (with its folder). The loop is its only writer; the fifo and its count file
//!     are written on the control class, one size at a time.
//!   - **Tokens, not caps.** On every look, after the controller's step, [`forseti::alloc::share`] says how many
//!     processes each job may run out of the controller's token total (the allocator design, 5.3.4: AIMD on the work
//!     slice's CPU pressure, capped by the mode): work-conserving, bounded by the job's measured parallelism, ordered by
//!     priority, dependents and gain; a frozen job holds no token. A job's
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
    /// The work slice's `MemoryMax`: the machine's ceiling, MiB.
    WorkMax { mib: u64 },
    /// The runner slice's CPU and IO weights.
    RunnerWeights { cpu: u32, io: u32 },
    /// A job slice's CPU weight.
    JobWeight { slice: String, cpu: u32 },
    /// A job slice's IO weight.
    JobIo { slice: String, io: u32 },
    /// The controller's slow of a job (the allocator design, 5.3.5): its slice's `MemoryHigh` at MIB (its use then) and
    /// its CPU weight at 1; none lifts both (`MemoryHigh` off, the weight back to the start).
    JobSlow { slice: String, mib: Option<u64> },
}

impl Order {
    /// The cgroup and the properties of this order.
    pub(crate) fn order(&self) -> (Unit, Props) {
        match self {
            Order::WorkMax { mib } => (Unit::Work, vec![("MemoryMax", format!("{mib}M"))]),
            Order::RunnerWeights { cpu, io } => (
                Unit::Root,
                vec![("CPUWeight", cpu.to_string()), ("IOWeight", io.to_string())],
            ),
            Order::JobWeight { slice, cpu } => (
                Unit::Named(slice.clone()),
                vec![("CPUWeight", cpu.to_string())],
            ),
            Order::JobIo { slice, io } => (
                Unit::Named(slice.clone()),
                vec![("IOWeight", io.to_string())],
            ),
            Order::JobSlow { slice, mib } => (
                Unit::Named(slice.clone()),
                match mib {
                    Some(m) => vec![("MemoryHigh", format!("{m}M")), ("CPUWeight", "1".into())],
                    None => vec![
                        ("MemoryHigh", "infinity".into()),
                        ("CPUWeight", WEIGHT_START.to_string()),
                    ],
                },
            ),
        }
    }
}

/// The weight of a CPU or IO share that nobody changed.
pub(crate) const WEIGHT_START: u32 = 100;

/// A job slice's limits at its start, the whole of its guard: `MemoryMax` is MAX_MIB (the machine's ceiling less the runaway
/// margin), so a runaway job meets its own limit before the work slice's, and the kernel ends it alone. `MemoryHigh` is off:
/// a job never sits throttled below its limit. The weights are the normal ones.
pub(crate) fn job_limits(max_mib: u64) -> Props {
    vec![
        ("MemoryMax", format!("{max_mib}M")),
        ("MemoryHigh", "infinity".to_string()),
        ("CPUWeight", WEIGHT_START.to_string()),
        ("IOWeight", WEIGHT_START.to_string()),
    ]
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
    /// The measured unit peaks the job was admitted with, MiB, biggest first.
    pub(super) units: Vec<u64>,
    /// The key's measured parallelism: the most tokens the job can use (none: the machine's cores).
    pub(super) parallel: Option<f64>,
    /// Its fifo, made with its first start.
    fifo: Option<Fifo>,
    /// The processes it may run at once now: its own first and the tokens `serve` wrote to its fifo.
    tokens: u32,
}

impl Entry {
    /// A job admitted with UNITS and PARALLEL.
    pub(super) fn admitted(units: Vec<u64>, parallel: Option<f64>) -> Entry {
        Entry {
            units,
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
            .or_insert_with(|| Entry::admitted(vec![], None));
        e.fifo = Some(Fifo {
            path: path.clone(),
            pool: Arc::new(Mutex::new(Some(pool))),
            turn: Arc::new(saman::Serial::new()),
        });
        e.tokens = 1;
        path
    }

    /// Sizes the pools to the budget now: the CPU and memory the machine can still give the jobs of the pool plus what
    /// they hold, less the cores a refused P1-P2 offer needs, shared by [`forseti::alloc::share`]. A fall is tokens at once
    /// (taken back as the jobs return them); a rise is tokens at once (no cap is raised for it: a job's memory is its fixed
    /// guard). The fifos' tokens and count files are written on the control class, one size at a time (the next `ready` sizes
    /// again).
    pub(super) fn pool_tick(&mut self, m: &forseti::MachineState, budget: &forseti::Budget) {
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
        let mine: Vec<String> = self
            .live
            .values()
            // a job whose pool is made is in the sharing from its start under way: its tokens are there when it runs
            .filter(|l| l.meta.spec.derived.jobserver && !l.ended())
            .map(|l| l.meta.r.job.clone())
            .filter(|id| self.pool_jobs.get(id).is_some_and(|e| e.fifo.is_some()))
            .collect();
        if mine.is_empty() {
            return;
        }
        // the cores a refused P1-P2 offer needs are kept for the sizing that uses them: a read that finds no pool, or a
        // sizing under way, leaves them for the next one (the concurrency audit, C13 b)
        let waiting_p12_cores = std::mem::take(&mut self.p12_cores);
        let mut pool_mib = 0;
        let mut jobs = vec![];
        for id in &mine {
            let run = m.running.iter().find(|r| &r.id.0 == id);
            if let Some(r) = run {
                pool_mib += r.reserve_mib.saturating_sub(r.current_mib);
            }
            let (Some(e), Some(l)) = (
                self.pool_jobs.get(id),
                self.live.values().find(|l| &l.meta.r.job == id),
            ) else {
                continue;
            };
            let unit_mib = self.unit_of(l, e);
            jobs.push(forseti::alloc::PoolJob {
                id: id.clone(),
                priority: l.meta.priority,
                dependents: l.meta.spec.derived.dependents,
                remaining_s: run.filter(|r| r.expected.known()).map_or(600.0, |r| {
                    (r.expected.minutes * 60.0 - m.now.saturating_sub(r.started) as f64).max(1.0)
                }),
                parallel: e.parallel,
                unit_mib,
                frozen: l.control.frozen_since_ms.is_some(),
            });
        }
        let room = forseti::alloc::Room {
            // the controller's token total (5.3.4: AIMD on the work slice's CPU pressure, capped by the mode): the one
            // figure of how many processes the jobs may run together; before its first look, the usable cores
            cores: self.link.tokens().unwrap_or(self.limits.cores_usable),
            // (a job that waits for room no longer takes memory back here: the controller holds starts and sheds by its
            // own rules)
            mem_mib: forseti::alloc::room_mib(budget.mem_mib, pool_mib),
            waiting_p12_cores,
        };
        let shares = forseti::alloc::share(&jobs, &room);
        // a job's memory is its guard's (a fixed cap, never raised or lowered here): the tokens are the share's
        let now: Vec<(String, u32)> = jobs
            .iter()
            .zip(&shares.tokens)
            .map(|(job, tokens)| (job.id.clone(), *tokens))
            .collect();
        // the same look counts each job's compilers: the parallelism its result records (`parallel`)
        self.pool_set(now, mine);
    }

    /// The memory one more token of a job costs: its unit figure, or the fixed one ([`forseti::grant::UNIT_MIB`]).
    fn unit_of(&self, l: &Live, e: &Entry) -> u64 {
        let default = l
            .meta
            .spec
            .derived
            .unit_mib
            .unwrap_or(forseti::grant::UNIT_MIB);
        e.units.first().map_or(default, |u| (*u).max(default))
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
                    .map(|id| {
                        let n = platform.job_procs(b, &id, "rustc");
                        (id, n)
                    })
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
        if self.runner_weights == Some(w) {
            return;
        }
        self.runner_weights = Some(w);
        self.pool_write(Order::RunnerWeights { cpu: w, io: w }, |s| {
            s.runner_weights = None;
        });
    }

    /// Asks the kernel to reclaim MIB of frozen job ID's memory (`memory.reclaim` of its container's cgroup; the
    /// allocator design, 5.3.5), on the control class. A reclaim that fails is said; the freeze stands.
    pub(super) fn pool_reclaim(&mut self, id: &str, mib: u64) {
        let (platform, job) = (self.platform.clone(), id.to_string());
        self.call(
            &calls::CONTROL,
            "pool-reclaim",
            None,
            move |b| platform.reclaim(b, &job, RECLAIM_FILE, mib),
            move |_s, _b, done| {
                if let Err(e) = done.and_then(|d| d) {
                    annall::eline!("sleipnir serve: the reclaim: {e}");
                }
                Next::Go
            },
        );
    }
}

/// The cgroup file of a frozen job's reclaim: the pool names it and orders the write ([`Serve::pool_reclaim`]).
pub(crate) const RECLAIM_FILE: &str = "memory.reclaim";
