//! The jobserver, one fifo per job (`<root>/jobserver/<job>/pool`), sized together from the one budget (the runners-repair
//! ledger, "F2 design: the allocation objective").
//!
//! - **One owner, one writer.** What `serve` keeps of a job that takes part is one [`Entry`] in `Serve::pool_jobs`, made at
//!   its admission and dropped at its end (with its folder). The loop is its only writer; the fifo and its count file are
//!   written on the control class, one size at a time.
//! - **One number for the tokens and the cap.** On every `ready`, [`forseti::alloc::share`] says how many processes each
//!   job may run (work-conserving, bounded by the job's measured parallelism, ordered by priority, dependents and gain).
//!   A job's memory cap is [`forseti::alloc::pool_cap`] of that number. A rise of the tokens that needs a higher cap raises
//!   the cap FIRST (under the admission lock, as a grow does), and the tokens follow when the cap is there; a fall is
//!   tokens at once and no cap goes down under a running job. So a burst of processes never passes the cap: a job that gets
//!   more tokens in the middle of a build is not `oom`-killed while the machine has room.
//! - **Per job, so the count is known.** One shared fifo cannot say who holds a token and cannot steer one to the job that
//!   finishes the check soonest; a fifo per job can: `serve` wrote its tokens.

use super::*;
use crate::linux::jobserver::Pool;
use crate::linux::resize;
use std::sync::{Arc, Mutex};

/// A job's fifo: its path (mounted in the job), the pool and the pool's turn. Each size takes the turn, takes the pool out
/// of its lock, sizes it with no lock held and puts it back ([`Pool::set_target_shared`]).
pub(super) struct Fifo {
    path: PathBuf,
    pool: Arc<Mutex<Option<Pool>>>,
    turn: Arc<saman::Serial>,
}

/// Why a cap was not raised: the text, and the typed refusal when the room said no.
struct NotRaised {
    why: String,
    refused: Option<resize::RaiseRefused>,
}

impl NotRaised {
    fn because(why: &str) -> NotRaised {
        NotRaised {
            why: why.into(),
            refused: None,
        }
    }
}

/// One sizing to do: the job, its pool and the pool's turn, and the processes the job may run.
type Sizing = (String, Arc<Mutex<Option<Pool>>>, Arc<saman::Serial>, u32);

/// One job of the pool.
pub(super) struct Entry {
    /// The measured unit peaks the job was admitted with, MiB, biggest first.
    pub(super) units: Vec<u64>,
    /// Its cap at admission, MiB: the base of [`forseti::alloc::pool_cap`].
    pub(super) base_mib: u64,
    /// The key's measured parallelism: the most tokens the job can use (none: the machine's cores).
    pub(super) parallel: Option<f64>,
    /// Its fifo, made with its first start.
    fifo: Option<Fifo>,
    /// The processes it may run at once now: its own first and the tokens `serve` wrote to its fifo.
    tokens: u32,
    /// The last refusal of a raise for this job, said once until it changes.
    refused: Option<resize::RaiseRefused>,
    /// The last reason a lowering of its cap was refused, said once until it changes.
    lower_said: Option<String>,
}

impl Entry {
    /// A job admitted with UNITS, a cap of BASE_MIB and PARALLEL.
    pub(super) fn admitted(units: Vec<u64>, base_mib: u64, parallel: Option<f64>) -> Entry {
        Entry {
            units,
            base_mib,
            parallel,
            fifo: None,
            tokens: 1,
            refused: None,
            lower_said: None,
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
        let base_mib = self.find(&r).map_or(0, |l| l.meta.grant.mem_cap_mib);
        let job = r.job.clone();
        self.call(
            &calls::CONTROL,
            "jobserver-open",
            None,
            move |b| Pool::open(b, &dir),
            move |s, b, done| {
                let fifo = match done.and_then(|made| made) {
                    Ok(pool) => {
                        let path = s.pool_made(&job, base_mib, pool);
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
        let running: Vec<(String, u64)> = self
            .live
            .values()
            .filter(|l| l.meta.started().is_some() && l.meta.spec.derived.jobserver && !l.ended())
            // the base of the cap is the one the job was admitted with, not the cap the raises made of it
            .map(|l| {
                (
                    l.meta.r.job.clone(),
                    l.meta.pool_base_mib.unwrap_or(l.meta.grant.mem_cap_mib),
                )
            })
            .collect();
        if running.is_empty() {
            return Next::Go;
        }
        let root = self.cfg.root.join("jobserver");
        let keep: BTreeSet<String> = running.iter().map(|r| r.0.clone()).collect();
        self.control("jobserver-clean", move |b| clean(b, &root, &keep));
        for (job, base_mib) in running {
            let dir = self.cfg.root.join("jobserver").join(&job);
            let next = self.call(
                &calls::CONTROL,
                "jobserver-open",
                None,
                move |b| Pool::open(b, &dir),
                move |s, b, done| match done.and_then(|made| made) {
                    Ok(pool) => {
                        s.pool_made(&job, base_mib, pool);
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
    /// restart, starts from its cap BASE_MIB). The fifo's path.
    fn pool_made(&mut self, job: &str, base_mib: u64, pool: Pool) -> PathBuf {
        let path = pool.path().to_path_buf();
        let e = self
            .pool_jobs
            .entry(job.to_string())
            .or_insert_with(|| Entry::admitted(vec![], base_mib, None));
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
    /// (taken back as the jobs return them); a rise whose cap is there is tokens at once; a rise that needs a higher
    /// cap raises the cap first ([`Serve::pool_raise`]) and the tokens follow it. The fifos' tokens and count files are
    /// written on the control class, one size at a time (the next `ready` sizes again).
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
        let (mut pool_cpu, mut pool_mib) = (0.0, 0);
        let mut jobs = vec![];
        for id in &mine {
            let run = m.running.iter().find(|r| &r.id.0 == id);
            if let Some(r) = run {
                pool_cpu += if r.expected.known() {
                    r.expected.cpu
                } else {
                    f64::from(r.cores)
                };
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
            });
        }
        let room = forseti::alloc::Room {
            cores: (budget.cpu + pool_cpu).max(0.0).floor() as u32,
            // the jobs that wait for room count in the sharing: the running jobs give memory back for them (the room's own
            // list of refusals, dropped when their need fits)
            mem_mib: forseti::alloc::after_waiting(
                forseti::alloc::room_mib(budget.mem_mib, pool_mib),
                &self.room.waiting_needs_mib(),
            ),
            waiting_p12_cores,
        };
        let shares = forseti::alloc::share(&jobs, &room);
        let machine_mib = self.limits.max_job_mib.unwrap_or(m.mem_total_mib);
        let (mut now, mut raises, mut lowers) = (vec![], vec![], vec![]);
        for (job, tokens) in jobs.iter().zip(&shares.tokens) {
            let (Some(e), Some(l)) = (
                self.pool_jobs.get(&job.id),
                self.live.values().find(|l| l.meta.r.job == job.id),
            ) else {
                continue;
            };
            // the room a cap may reach: the machine's, and the job's own maximum when it wrote one (a user's `mem_mib`)
            let hard = forseti::ceiling::hard(l.meta.spec.mem_mib.max, Some(machine_mib));
            let units: Vec<(String, u64)> = e.units.iter().map(|u| (String::new(), *u)).collect();
            let default_unit = l.meta.spec.derived.unit_mib.unwrap_or(self.sizing.unit_mib);
            let cap_for =
                |n: u32| forseti::alloc::pool_cap(e.base_mib, n, &units, default_unit, u64::MAX);
            // never more tokens than the cap can be raised to: under the job's maximum, and into the job's own room, the
            // one computation the raise checks again under the admission lock ([`forseti::alloc::room_mib`])
            let run = m.running.iter().find(|r| r.id.0 == job.id);
            let (held, used) = run.map_or((0, 0), |r| {
                (r.reserve_mib.saturating_sub(r.current_mib), r.current_mib)
            });
            let own_room = forseti::alloc::room_mib(budget.mem_mib, held);
            let cap_now = l.meta.grant.mem_cap_mib;
            let fits = |n: u32| {
                let to = cap_for(n);
                to <= hard.max(e.base_mib) && (to <= cap_now || to.saturating_sub(used) <= own_room)
            };
            let tokens = (1..=*tokens).rev().find(|n| fits(*n)).unwrap_or(1);
            let need = cap_for(tokens).min(hard.max(e.base_mib));
            if tokens <= e.parallelism() || cap_now >= need {
                now.push((job.id.clone(), tokens));
                // The cap follows the tokens that EXIST down (a token a running `rustc` holds comes back to the fifo when
                // it ends, and the next sizing counts it): to what they need, never under the job's use and its margin,
                // and never for less than a step (no lowering that the next sizing must undo). Its room is the machine's
                // again for a job that waits for a raise.
                let keep = cap_for(tokens.max(e.parallelism())).min(hard.max(e.base_mib));
                let floor = e.base_mib.max(used.saturating_add(used / 4));
                let to = keep.max(floor);
                if run.is_some()
                    && l.meta.started().is_some()
                    && cap_now >= to.saturating_add(resize::GROW_MIN_STEP_MIB)
                {
                    lowers.push((job.id.clone(), to));
                }
            } else if l.meta.started().is_some() {
                raises.push((job.id.clone(), need, tokens));
            }
            // a job not started has no container to raise: its tokens come with the first `ready` after its start
        }
        // the same look counts each job's compilers: the parallelism its result records (`parallel`)
        self.pool_set(now, mine);
        // a lowering gives room: the raises wait for the `ready` that its end asks (the room changed), not for a timer
        if lowers.is_empty() {
            for (id, to, tokens) in raises {
                self.pool_raise(&id, to, tokens, &m.running);
            }
        }
        for (id, to) in lowers {
            self.pool_lower(&id, to, &m.running);
        }
    }

    /// Job ID's cap lowered to TO_MIB, after the tokens it carried were taken back ([`Serve::pool_set`]): under the
    /// admission lock, with the reservation falling by what is given back ([`admit::lower`]). The end asks a `ready`: the
    /// room that it freed is the next sizing's. A lowering the platform or the job's use refuses is said once for each
    /// change of its reason; the cap stays.
    fn pool_lower(&mut self, id: &str, to_mib: u64, ours: &[forseti::RunningJob]) {
        let Some((key, l)) = self.live.iter().find(|(k, l)| k.0 == id && !l.ended()) else {
            return;
        };
        let key = key.clone();
        if self.busy(&key) || self.paused.iter().any(|p| p.as_str() == id) {
            return;
        }
        let g = admit::Grow {
            job: resize::Sized {
                job: forseti::JobId(id.to_string()),
                container: String::new(),
                machine: String::new(),
                cap_mib: l.meta.grant.mem_cap_mib,
                current_mib: 0,
                max_mib: forseti::ceiling::hard(l.meta.spec.mem_mib.max, None),
            },
            reservation: admit::reservation_job(id, l.meta.r.attempt),
            head: self.head,
        };
        let (ctx, ours) = (self.ctx(), ours.to_vec());
        let (dir, mut meta) = (l.dir.clone(), l.meta.clone());
        let (job, k) = (id.to_string(), key.clone());
        let work = move |b: &saman::Blocking| {
            let p = &ctx.platform;
            let g = admit::Grow {
                job: p
                    .sized(b, &job, g.job.cap_mib, g.job.max_mib)
                    .ok_or_else(|| NotRaised::because("the platform names no container for it"))?,
                ..g
            };
            let here = admit::Here {
                b,
                probe: &**p,
                limits: &ctx.limits,
                scheduler: &ctx.scheduler,
                ours: &ours,
                now: now_s(),
            };
            match admit::lower(b, &here, &g, to_mib, |r| p.resize(b, r)) {
                Ok(Some(r)) => {
                    annall::eline!(
                        "sleipnir serve: {job} is lowered from {} to {} MiB, its tokens are back",
                        r.from_mib,
                        r.to_mib
                    );
                    meta.grant.mem_cap_mib = r.to_mib;
                    meta.grant.reserve_mib =
                        meta.grant.reserve_mib.saturating_sub(r.released_mib());
                    if let Err(e) = attempts::write_meta(b, &dir, &meta) {
                        annall::eline!("sleipnir serve: {job}'s lowered grant: {e}");
                    }
                    Ok((r.to_mib, r.released_mib()))
                }
                Ok(None) => Err(NotRaised::because("its cap is there already")),
                Err(e) => Err(NotRaised {
                    why: e.why,
                    refused: None,
                }),
            }
        };
        let id = id.to_string();
        let then = move |s: &mut Serve<W>,
                         b: &saman::Blocking,
                         done: villa::Result<Result<(u64, u64), NotRaised>>| {
            match done {
                Ok(Ok((to, released))) => {
                    if let Some(l) = s.live.get_mut(&k) {
                        l.meta.grant.mem_cap_mib = to;
                        l.meta.grant.reserve_mib =
                            l.meta.grant.reserve_mib.saturating_sub(released);
                    }
                    if let Some(e) = s.pool_jobs.get_mut(&id) {
                        e.lower_said = None;
                    }
                    // the room is the machine's again: the sizing that waited for it is owed now (an event)
                    s.last_ready = Instant::now();
                    return s.ready(b);
                }
                Ok(Err(no)) => {
                    let new = s.pool_jobs.get_mut(&id).is_some_and(|e| {
                        e.lower_said.replace(no.why.clone()).as_deref() != Some(&no.why)
                    });
                    if new {
                        annall::eline!("sleipnir serve: {id}'s cap is not lowered: {}", no.why);
                    }
                }
                Err(e) => annall::eline!("sleipnir serve: {}'s lowering: {e}", k.0),
            }
            Next::Go
        };
        self.call(&calls::ADMIT, "pool-lower", Some(key), work, then);
    }

    /// The memory one more token of a job costs: its unit figure, or the machine's.
    fn unit_of(&self, l: &Live, e: &Entry) -> u64 {
        let default = l.meta.spec.derived.unit_mib.unwrap_or(self.sizing.unit_mib);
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

    /// Job ID's cap raised to TO_MIB, ahead of the TOKENS that need it: under the admission lock, as a grow does, with the
    /// reservation holding what it added. Only when the cap is there do the tokens follow ([`Serve::pool_set`]); a raise
    /// the machine has no room for leaves the tokens where they are (the next `ready` asks again).
    fn pool_raise(&mut self, id: &str, to_mib: u64, tokens: u32, ours: &[forseti::RunningJob]) {
        let Some((key, l)) = self.live.iter().find(|(k, l)| k.0 == id && !l.ended()) else {
            return;
        };
        let key = key.clone();
        if self.busy(&key) || self.paused.iter().any(|p| p.as_str() == id) {
            return;
        }
        let max_mib = forseti::ceiling::hard(l.meta.spec.mem_mib.max, None);
        let g = admit::Grow {
            // the platform names the container and reads its use: the cap here is the one it says
            job: resize::Sized {
                job: forseti::JobId(id.to_string()),
                container: String::new(),
                machine: String::new(),
                cap_mib: l.meta.grant.mem_cap_mib,
                current_mib: 0,
                max_mib,
            },
            reservation: admit::reservation_job(id, l.meta.r.attempt),
            head: self.head,
        };
        let (ctx, ours) = (self.ctx(), ours.to_vec());
        let (dir, mut meta) = (l.dir.clone(), l.meta.clone());
        let (job, k) = (id.to_string(), key.clone());
        let work = move |b: &saman::Blocking| {
            let p = &ctx.platform;
            let mut g = g;
            // the platform's own view of the job's container, as a grow has it
            g.job = p
                .sized(b, &job, g.job.cap_mib, g.job.max_mib)
                .ok_or_else(|| NotRaised::because("the platform names no container for it"))?;
            let here = admit::Here {
                b,
                probe: &**p,
                limits: &ctx.limits,
                scheduler: &ctx.scheduler,
                ours: &ours,
                now: now_s(),
            };
            match admit::raise(b, &here, &g, to_mib, |r| p.resize(b, r)) {
                Ok(Some(r)) => {
                    annall::eline!(
                        "sleipnir serve: {job} is raised from {} to {} MiB for its tokens",
                        r.from_mib,
                        r.to_mib
                    );
                    meta.grant.mem_cap_mib = r.to_mib;
                    meta.grant.reserve_mib += r.delta_mib();
                    if let Err(e) = attempts::write_meta(b, &dir, &meta) {
                        annall::eline!("sleipnir serve: {job}'s raised grant: {e}");
                    }
                    Ok((r.to_mib, r.delta_mib()))
                }
                Ok(None) => Err(NotRaised::because("its cap is there already")),
                Err(e) => Err(NotRaised {
                    why: e.why,
                    refused: e.raise,
                }),
            }
        };
        let id = id.to_string();
        let then = move |s: &mut Serve<W>,
                         _b: &saman::Blocking,
                         done: villa::Result<Result<(u64, u64), NotRaised>>| {
            match done {
                Ok(Ok((to, delta))) => {
                    if let Some(l) = s.live.get_mut(&k) {
                        l.meta.grant.mem_cap_mib = to;
                        l.meta.grant.reserve_mib += delta;
                    }
                    if let Some(e) = s.pool_jobs.get_mut(&id) {
                        e.refused = None;
                    }
                    // the cap is there: the tokens follow it
                    s.pool_set(vec![(id.clone(), tokens)], vec![id]);
                }
                // a refusal is said once for each change of it, and the job's result records it (`parallel`)
                Ok(Err(no)) => match no.refused {
                    Some(r) => {
                        let changed = s.pool_jobs.get_mut(&id).is_some_and(|e| {
                            let changed = e.refused != Some(r);
                            e.refused = Some(r);
                            changed
                        });
                        if changed {
                            annall::eline!("sleipnir serve: {id}'s cap can't be raised: {r}");
                            if let Some(l) = s.live.get_mut(&k) {
                                l.parallel.refused(now_s(), r.need_mib, r.room_mib);
                            }
                        }
                    }
                    None => annall::eline!("sleipnir serve: {id}'s cap is not raised: {}", no.why),
                },
                Err(e) => annall::eline!("sleipnir serve: {}'s raise: {e}", k.0),
            }
            Next::Go
        };
        self.call(&calls::ADMIT, "pool-raise", Some(key), work, then);
    }
}
