//! The learned limit of a machine's disk jobs, applied to the hub's offers: a disk job is offered to a runner only while
//! fewer disk jobs run there than the number that its disk takes well ([`forseti::disk_learn`]). A light job passes.
//!
//! **One owner and one writer.** The number is a function of `jobs.db` alone: the recorded runs of the last
//! [`LIMIT_WINDOW_S`] (`rq_disk`) and the times that a disk job waited for a place (the `meta` key [`WAITED`]). The
//! store's writer computes it when one of them changes (a result, the end of a job) and when the queue starts, and
//! publishes it here. Nothing else writes it, no timer refreshes it, and a restart computes it again from the file.
//! Until that first computation is done, a machine has the start value.
//!
//! **Only the hub decides.** Every job on a runner starts from the hub's offer, so the runner needs no second check, and
//! no offer is refused for the disk.

use super::*;
use forseti::disk_learn::{self, LIMIT_WINDOW_S, Rule};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// The `meta` key of the times that a disk job waited for a place, by machine.
const WAITED: &str = "disk_waited";

/// How long a time of waiting is kept, in seconds: as long as `jobs/disk` may read.
const WAITED_KEPT_S: u64 = 30 * 86_400;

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
}

impl DiskLimit {
    /// The number of MACHINE.
    pub(super) fn number(&self, machine: &str) -> u32 {
        let rule = Rule::default();
        let learned = saman::lock(&self.learned).get(machine).copied();
        learned.unwrap_or(rule.start.max(rule.floor))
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

    /// How many disk jobs work on runner MACHINE (offered, running, detached or stopping there). A frozen job does no disk
    /// work and holds no place; when it goes on, more may run than the number, and only new starts wait then.
    fn disk_jobs_on(&self, machine: &str) -> u32 {
        let live = self.store.live_arcs();
        let on = live.iter().filter(|j| {
            let frozen = matches!(j.phase, Phase::Frozen { .. });
            !frozen && j.phase.runner() == Some(machine) && !is_canary(&j.id)
        });
        on.filter(|j| self.is_disk_job_on(&j.spec, machine)).count() as u32
    }

    /// The number that limits the disk jobs of runner MACHINE, whose last state is RD; none: the settings switch the limit
    /// off for its kind.
    pub(super) fn disk_limit_of(&self, machine: &str, rd: &ReadyNow) -> Option<u32> {
        let targets = self.settings_of(machine, None).control;
        let on = targets.of(rd.state.role, rd.state.mode).disk_limit;
        on.unwrap_or(true).then(|| self.disk_limit.number(machine))
    }

    /// Why SPEC waits for the disk limit of runner MACHINE, whose last state is RD: it is a disk job, and as many disk
    /// jobs run there as the number. A light job never waits, and a machine with no disk job takes one.
    pub(super) fn disk_limit_wait(
        &self,
        spec: &JobSpec,
        machine: &str,
        rd: &ReadyNow,
    ) -> Option<WaitReason> {
        let limit = self.disk_limit_of(machine, rd)?;
        if !self.is_disk_job_on(spec, machine) {
            return None;
        }
        let running = self.disk_jobs_on(machine);
        (running >= limit).then_some(WaitReason::DiskLimit { running, limit })
    }

    /// How many queued jobs wait for the disk limit, by the machine whose limit holds them.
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
                if matches!(r.reason, WaitReason::DiskLimit { .. }) {
                    *out.entry(r.machine.clone()).or_default() += 1;
                }
            }
        }
        out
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
            let mut held = saman::lock(&learned);
            if *held != numbers {
                *held = numbers;
                moved.store(true, SeqCst);
            }
            Ok(())
        });
    }
}
