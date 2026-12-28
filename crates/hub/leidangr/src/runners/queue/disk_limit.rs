//! The learned limit of a machine's disk jobs, applied to the hub's offers: a disk job is offered to a runner only while
//! fewer disk jobs of its priority or higher run there than the number that its disk takes well
//! ([`forseti::disk_learn`]). A light job passes. A more urgent disk job that waits there keeps one place, and while it
//! waits for the limit, its memory too.
//!
//! **One owner and one writer.** The number is a function of `jobs.db` alone: the recorded runs of the last
//! [`LIMIT_WINDOW_S`] (`rq_disk`) and the times that a disk job waited for a place (the `meta` key [`WAITED`]). The
//! store's writer computes it when a job ends and when the queue starts, and publishes it here. Nothing else writes it,
//! no timer refreshes it, and a restart computes it again from the file. Until that first computation is done, a machine
//! has the start value.
//!
//! **Only the hub decides.** Every job on a runner starts from the hub's offer, so the runner needs no second check, and
//! no offer is refused for the disk.

use super::*;
use forseti::disk_learn::{self, LIMIT_WINDOW_S, LOOK_S, Rule};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// The `meta` key of the times that a disk job waited for a place, by machine.
const WAITED: &str = "disk_waited";

/// How long a time of waiting is kept, in seconds: as long as the number reads.
const WAITED_KEPT_S: u64 = LIMIT_WINDOW_S + LOOK_S;

/// By machine: the times that a disk job waited for a place there, from and to in seconds since the epoch (to
/// `u64::MAX`: it waits now).
pub(super) type Waited = BTreeMap<String, Vec<(u64, u64)>>;

/// The numbers as the store's writer last computed them.
#[derive(Default)]
pub(super) struct DiskLimit {
    /// By machine. Its one writer is the store's writer ([`Queue::publish_disk_limits`]).
    learned: Arc<std::sync::Mutex<BTreeMap<String, u32>>>,
    /// A number changed since the owner last looked: it places again.
    moved: Arc<AtomicBool>,
    /// The machines that the owner last wrote as waiting; none: nothing written since it started.
    told: Option<BTreeSet<String>>,
    /// The priority that each job counts with: the one that the last pass ordered it by ([`forseti::ordered_priority`]:
    /// the lifted one, or its own raised by its wait, whichever is higher), so the order and the limit agree.
    pub(super) ranks: HashMap<JobId, Priority>,
    /// A job ended at this time: the turn that says it computes the numbers once, when it ends.
    pub(super) due: Option<u64>,
}

impl DiskLimit {
    /// The number of MACHINE.
    pub(super) fn number(&self, machine: &str) -> u32 {
        let rule = Rule::default();
        let learned = saman::lock(&self.learned).get(machine).copied();
        learned.unwrap_or(rule.start).max(rule.floor)
    }

    /// Whether a number changed since the last call.
    pub(super) fn take_moved(&self) -> bool {
        self.moved.swap(false, SeqCst)
    }
}

/// The times that a disk job waited, as C keeps them.
pub(super) fn read_waited(c: &urdr::Connection) -> Result<Waited, urdr::Error> {
    let text = urdr::meta(c, WAITED)?;
    Ok(text
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default())
}

/// The machines WAITING have a disk job that waits for a place at NOW, and no other machine has one.
fn mark(c: &urdr::Connection, waiting: &BTreeSet<String>, now: u64) -> Result<(), urdr::Error> {
    let mut all = read_waited(c)?;
    for (machine, times) in &mut all {
        if let Some(last) = times.last_mut()
            && last.1 == u64::MAX
            && !waiting.contains(machine)
        {
            last.1 = now;
        }
        times.retain(|t| t.1 >= now.saturating_sub(WAITED_KEPT_S));
    }
    for machine in waiting {
        let times = all.entry(machine.clone()).or_default();
        if times.last().is_none_or(|t| t.1 != u64::MAX) {
            times.push((now, u64::MAX));
        }
    }
    all.retain(|_, times| !times.is_empty());
    let text = serde_json::to_string(&all).unwrap_or_default();
    urdr::set_meta(c, WAITED, &text)
}

impl Core {
    /// Whether SPEC is a disk job on MACHINE: its recorded runs there say it, and a new key is one.
    fn is_disk_job_on(&self, spec: &JobSpec, machine: &str) -> bool {
        let key = forseti::history_key(spec);
        let rows = self.history.get(&key).and_then(|m| m.get(machine));
        let io: Vec<u64> = rows.into_iter().flatten().map(|h| h.io_mib).collect();
        disk_learn::is_disk_job(&io, &Rule::default())
    }

    /// The priority that job ID, of its own priority OWN, counts with: what the last pass ordered it by, else OWN. A job
    /// that runs counts so too: a priority only rises with time and never over P2, so a job that got its place by its age
    /// keeps counting against the jobs it went before, and jobs of one age can not pass the number one after the other.
    fn counts_with(&self, id: &str, own: Priority) -> Priority {
        let rank = self.disk_limit.ranks.get(&JobId(id.to_string()));
        rank.copied().unwrap_or(own)
    }

    /// The places of runner MACHINE that a disk job of priority PRIO finds taken, and whether any disk job works there.
    /// Taken: each disk job of its priority or a higher one that works there (offered, running, detached or stopping),
    /// and one more while a disk job of a higher priority waits there for room or for a place. A frozen job does no disk
    /// work and holds none; when it goes on, more may run than the number, and only new starts wait then.
    fn disk_places(&self, machine: &str, prio: Priority) -> (u32, bool) {
        let (mut taken, mut works, mut first_waits) = (0, false, false);
        for j in self.store.live_arcs() {
            let on = j.phase.runner() == Some(machine) && !matches!(j.phase, Phase::Frozen { .. });
            let waits = wait_on(&j, machine).is_some_and(|why| {
                super::place::room_need(why).is_some()
                    || matches!(why, WaitReason::DiskLimit { kept_mib: 0, .. })
            });
            if !(on || waits) || is_canary(&j.id) || !self.is_disk_job_on(&j.spec, machine) {
                continue;
            }
            if on {
                works = true;
                taken += u32::from(self.counts_with(&j.id, j.own) >= prio);
            } else {
                first_waits |= self.counts_with(&j.id, j.own) > prio;
            }
        }
        (taken + u32::from(first_waits), works)
    }

    /// The number that limits the disk jobs of runner MACHINE, whose last state is RD; none: the settings switch the limit
    /// off for its kind.
    pub(super) fn disk_limit_of(&self, machine: &str, rd: &ReadyNow) -> Option<u32> {
        let targets = self.settings_of(machine, None).control;
        let on = targets.of(rd.state.role, rd.state.mode).disk_limit;
        on.unwrap_or(true).then(|| self.disk_limit.number(machine))
    }

    /// Why JOB waits for the disk limit of runner MACHINE, whose last state is RD: it is a disk job, and as many places
    /// are taken there as the number. A light job never waits, and a machine where no disk job works takes one.
    pub(super) fn disk_limit_wait(
        &self,
        job: &Job,
        machine: &str,
        rd: &ReadyNow,
    ) -> Option<WaitReason> {
        let limit = self.disk_limit_of(machine, rd)?;
        if !self.is_disk_job_on(&job.spec, machine) {
            return None;
        }
        let prio = self.counts_with(&job.id.0, job.own);
        let (running, works) = self.disk_places(machine, prio);
        (works && running >= limit).then_some(WaitReason::DiskLimit {
            running,
            limit,
            kept_mib: 0,
        })
    }

    /// Why JOB with estimate EST waits for the memory that runner MACHINE keeps: a more urgent disk job waits there for
    /// the disk limit, and JOB does not fit beside its need in the FREE MiB that STATE has. A job that ends within one
    /// look of the rule is not held: it gives the memory back before the number can move.
    pub(super) fn disk_memory_kept(
        &self,
        job: &Job,
        est: &forseti::estimate::KeyEstimate,
        (state, free): (&forseti::control::StateFrame, i64),
        machine: &str,
        rd: &ReadyNow,
    ) -> Option<WaitReason> {
        let limit = self.disk_limit_of(machine, rd)?;
        if est.wall_p95_s.is_some_and(|s| s <= LOOK_S as f64) {
            return None;
        }
        let prio = self.counts_with(&job.id.0, job.own);
        let held = |j: &QJob| {
            self.counts_with(&j.id, j.own) > prio
                && matches!(
                    wait_on(j, machine),
                    Some(WaitReason::DiskLimit { kept_mib: 0, .. })
                )
        };
        let need = |j: &QJob| {
            let est = self.estimate_on(
                &j.spec,
                j.place.sizing.as_ref(),
                machine,
                j.evictions,
                !j.oom_grants.is_empty(),
            );
            let counted = est.counted_mib(self.pause_swap_of(machine)).unwrap_or(0);
            counted.max(j.spec.mem_mib.min)
        };
        let live = self.store.live_arcs();
        let kept = live.iter().filter(|j| held(j)).map(|j| need(j)).max()?;
        let beside = free.saturating_sub_unsigned(kept);
        forseti::control::fits(est, job.spec.mem_mib.min, state, beside)
            .is_err()
            .then(|| WaitReason::DiskLimit {
                running: self.disk_places(machine, prio).0,
                limit,
                kept_mib: kept,
            })
    }

    /// How many queued disk jobs wait for the disk limit, by the machine whose limit holds them. A job that waits for
    /// kept memory is not one.
    pub(super) fn disk_limit_waiters(&self) -> BTreeMap<String, usize> {
        let mut out: BTreeMap<String, usize> = BTreeMap::new();
        for j in self.store.live_arcs() {
            let Phase::Ready {
                why: Why::Machines(each),
                ..
            } = &j.phase
            else {
                continue;
            };
            for r in each {
                if matches!(r.reason, WaitReason::DiskLimit { kept_mib: 0, .. }) {
                    *out.entry(r.machine.clone()).or_default() += 1;
                }
            }
        }
        out
    }
}

/// Why queued job JOB waits for runner MACHINE, as the last placement said it.
fn wait_on<'a>(job: &'a QJob, machine: &str) -> Option<&'a WaitReason> {
    let Phase::Ready {
        why: Why::Machines(each),
        ..
    } = &job.phase
    else {
        return None;
    };
    each.iter()
        .find(|r| r.machine == machine)
        .map(|r| &r.reason)
}

impl Queue {
    /// Computes the numbers when a job of this turn ended: once, however many ended.
    pub(super) fn publish_due(st: &mut Core) {
        if let Some(now) = st.disk_limit.due.take() {
            Self::publish_disk_limits(st, now);
        }
    }
}

impl Queue {
    /// Writes which machines have a disk job that waits for a place at NOW, when that changed. A minute in which one
    /// waited lets the number go up.
    pub(super) fn note_disk_waits(st: &mut Core, now: u64) {
        let waiting: BTreeSet<String> = st.disk_limit_waiters().into_keys().collect();
        if st.disk_limit.told.as_ref() == Some(&waiting) {
            return;
        }
        st.disk_limit.told = Some(waiting.clone());
        Self::record_disk(st, move |c| mark(c, &waiting, now));
    }

    /// Computes the number of each machine from the file at NOW, on the store's writer, after what was sent before.
    pub(super) fn publish_disk_limits(st: &mut Core, now: u64) {
        let open = st.open_attempts();
        let (learned, moved) = (st.disk_limit.learned.clone(), st.disk_limit.moved.clone());
        Self::record_disk(st, move |c| {
            let rule = Rule::default();
            let runs = super::disk_runs::read_runs(c, now.saturating_sub(LIMIT_WINDOW_S), &open)?;
            let waited = read_waited(c)?;
            let numbers: BTreeMap<String, u32> = runs
                .into_iter()
                .map(|(machine, of)| {
                    let times = waited.get(&machine).map_or(&[][..], Vec::as_slice);
                    let n = disk_learn::learned(&of, times, &rule);
                    (machine, n)
                })
                .collect();
            // a machine with no figure has the start value: only a number that differs asks for a pass
            let start = rule.start.max(rule.floor);
            let mut held = saman::lock(&learned);
            let of = |all: &BTreeMap<String, u32>, m: &String| all.get(m).map_or(start, |n| *n);
            let mut machines = held.keys().chain(numbers.keys());
            if machines.any(|m| of(&held, m) != of(&numbers, m)) {
                moved.store(true, SeqCst);
            }
            *held = numbers;
            Ok(())
        });
    }
}
