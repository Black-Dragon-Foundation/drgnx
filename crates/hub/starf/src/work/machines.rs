//! The machines the Work space shows (docs/develop/work-space.md, "Machines"): `local`, always, and those a user
//! connection reported (`machines/report`, from jobq) that have not yet expired.
//!
//! [`Registry`] is pure: it takes the time as an argument. [`Machines`] holds one behind the hub's lock, and the
//! handlers and [`run`] keep it current and publish one change of `machines` on the bus when the list changed.
//!
//! Also `machines/move` ([`move_to`]): the user moves a job, or a session's next jobs, to another machine; a job that
//! runs is never stopped here, a card asks first and only its Restart moves it ([`card_settled`]).

use crate::agents::session::invalid;
use crate::clock;
use crate::dispatch::Caller;
use crate::host::Host;
use runstav::methods::Empty;
use runstav::methods::work::{Machine, MachineReport, MachinesList, MoveParams, MoveResult, Slot};
use runstav::wire::Error;
use serde_json::json;
use vegvisir::RunnerFact;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often an expired report is looked for when nothing else wakes the hub's sweeper.
const SWEEP: Duration = Duration::from_secs(2);

/// The machine every hub has.
pub const LOCAL: &str = "local";

/// Reports and the local slots; no clock, no I/O.
#[derive(Debug, Default)]
pub struct Registry {
    remote: BTreeMap<String, Reported>,
    local: Vec<Slot>,
    /// The runners the hub keeps (`runners/registry`): listed after `local`, never expiring.
    runners: Vec<String>,
}

#[derive(Debug)]
struct Reported {
    slots: Vec<Slot>,
    lease: Lease,
}

/// A reporting machine's lease: the one state a report has. A report grants [`Lease::Held`] until a time; the sweep
/// that finds the time passed moves it to [`Lease::Expired`], the typed exit (the machine leaves the list), and a later
/// report grants a new lease.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lease {
    Held { until: f64 },
    Expired { at: f64 },
}

impl Registry {
    /// Machine M's lease: none for a machine that never reported (and for `local` and the runners, which hold none).
    pub fn lease(&self, m: &str) -> Option<Lease> {
        self.remote.get(m).map(|r| r.lease)
    }

    /// R stands from NOW for its ttl: a new lease; a second report for the machine replaces the first.
    pub fn report(&mut self, r: MachineReport, now: f64) {
        self.remote.insert(
            r.machine,
            Reported {
                slots: r.slots,
                lease: Lease::Held { until: now + r.ttl },
            },
        );
    }

    /// Move the leases that ended by NOW (held until NOW or earlier) to [`Lease::Expired`], once; their machines' names,
    /// sorted. `local` holds no lease.
    pub fn expire(&mut self, now: f64) -> Vec<String> {
        let mut gone = vec![];
        for (m, r) in &mut self.remote {
            if matches!(r.lease, Lease::Held { until } if until <= now) {
                r.lease = Lease::Expired { at: now };
                gone.push(m.clone());
            }
        }
        gone
    }

    /// The local machine's slots as the job pool has them now. True when that changed the list.
    pub fn set_local(&mut self, slots: Vec<Slot>) -> bool {
        let changed = self.local != slots;
        self.local = slots;
        changed
    }

    /// The hub's runners, by name. True when that changed the list.
    /// The hub's own machine is `local` already (one row): a runner of that name, its in-process one, is not listed.
    pub fn set_runners(&mut self, mut names: Vec<String>) -> bool {
        names.retain(|n| n != LOCAL);
        names.sort();
        names.dedup();
        let changed = self.runners != names;
        self.runners = names;
        changed
    }

    /// `local` first, then the runners by name, then the reported machines by name (a report under a runner's name
    /// is the runner's own and is not listed twice).
    pub fn list(&self) -> Vec<Machine> {
        let mut v = vec![Machine {
            machine: LOCAL.to_string(),
            slots: self.local.clone(),
            local: true,
            lease_until: None,
        }];
        v.extend(self.runners.iter().map(|m| Machine {
            machine: m.clone(),
            slots: Vec::new(),
            local: false,
            lease_until: None,
        }));
        v.extend(
            self.remote
                .iter()
                .filter(|(m, _)| !self.runners.contains(m))
                .filter_map(|(m, r)| match r.lease {
                    Lease::Held { until } => Some(Machine {
                        machine: m.clone(),
                        slots: r.slots.clone(),
                        local: false,
                        lease_until: Some(until),
                    }),
                    Lease::Expired { .. } => None,
                }),
        );
        v
    }
}

/// The hub's registry.
#[derive(Default)]
pub struct Machines {
    reg: Mutex<Registry>,
    /// The bus this registry is the owner of `machines` on, once the hub made it so ([`Machines::publish_to`]).
    bus: std::sync::OnceLock<straumr::Volatile>,
}

impl Machines {
    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        saman::lock(&self.reg)
    }

    /// This registry is the owner of `machines` on BUS from now on: its truth is memory, so the instance is made for this
    /// run of the hub, and each change of the list is one change there.
    pub fn publish_to(&self, bus: &straumr::Bus, instance: String) {
        if self
            .bus
            .set(straumr::Volatile::new(bus, "machines", instance))
            .is_err()
        {
            tracing::warn!("the machines publish on a bus already");
        }
    }

    /// The list changed to LIST (the registry's lock is released): one change on the bus naming every machine in it.
    fn transition(&self, list: &[Machine]) {
        if let Some(owner) = self.bus.get() {
            owner.transition(straumr::Delta::Machines {
                names: list.iter().map(|m| m.machine.clone()).collect(),
            });
        }
    }
}

/// The local pool as slots: one per agent-job slot, the busy ones held by "a job" (the pool does not say which).
async fn local_slots(f: &dyn Host) -> Vec<Slot> {
    let stjorn::host::SlotCounts { total, free } = match f.jobs().slot_counts().await {
        Ok(Some(counts)) => counts,
        Ok(None) => return Vec::new(),
        // no answer is not "no slots": one slot that says why
        Err(e) => {
            return vec![Slot {
                id: LOCAL.to_string(),
                holder: Some(e.message().to_string()),
                kind: "agent-job".to_string(),
            }];
        }
    };
    (0..total)
        .map(|i| Slot {
            id: format!("{LOCAL}-{}", i + 1),
            holder: (i < total.saturating_sub(free)).then(|| "job".to_string()),
            kind: "agent-job".to_string(),
        })
        .collect()
}

/// Bring the registry up to date (the local pool, expiries) and tell the subscribers when the list changed.
async fn refresh(f: &dyn Host) -> Vec<Machine> {
    let local = local_slots(f).await;
    let (list, changed) = {
        let mut g = f.machines().lock();
        let before = g.list();
        g.expire(clock::wall_secs());
        g.set_local(local);
        let after = g.list();
        let changed = before != after;
        (after, changed)
    };
    if changed {
        f.machines().transition(&list);
    }
    list
}

/// The local slots the hub starts with, read once the job pool is open and before anything is served: they are the
/// list's first state, not a change, so the first sweep publishes no change.
pub async fn seed(f: &dyn Host) {
    let local = local_slots(f).await;
    f.machines().lock().set_local(local);
}

/// The hub's runners are these (`runners/*`): they join the list after `local`, and the subscribers hear of a change.
pub fn set_runners(f: &dyn Host, runners: Vec<(String, RunnerFact, u32)>) {
    let names: Vec<String> = runners.into_iter().map(|r| r.0).collect();
    let (list, changed) = {
        let mut g = f.machines().lock();
        let before = g.list();
        g.set_runners(names);
        let after = g.list();
        let changed = before != after;
        (after, changed)
    };
    if changed {
        f.machines().transition(&list);
    }
}

/// `machines/report`. The caller is a user connection (the registry's class table).
pub async fn report(f: &dyn Host, _: &Caller, p: MachineReport) -> Result<Machine, Error> {
    let name = p.machine.clone();
    refresh(f).await;
    let (list, changed) = {
        let mut g = f.machines().lock();
        let before = g.list();
        g.report(p, clock::wall_secs());
        let after = g.list();
        let changed = before != after;
        (after, changed)
    };
    if changed {
        f.machines().transition(&list);
    }
    Ok(list
        .into_iter()
        .find(|m| m.machine == name)
        .expect("the machine just reported"))
}

/// `machines/list`.
pub async fn list(f: &dyn Host, _: &Caller, _: Empty) -> Result<MachinesList, Error> {
    Ok(MachinesList {
        machines: refresh(f).await,
    })
}

/// The sweeper: expired reports leave the list, and a job starting or ending is seen in the local slots, even when
/// nobody asks. Runs for the life of the hub. It waits on the clock only (an advance waits for a woken task to wait
/// on the clock again, and a task parked on a channel would be named busy).
pub async fn run(f: Arc<dyn Host>) {
    // expiry is by time, and the local slots announce nothing: a schedule by its nature
    let mut sweep = stund::Schedule::every("expired machine reports and the local slots", SWEEP);
    loop {
        sweep.next().await;
        refresh(&f).await;
    }
}

/// The kind of the card that asks whether to restart a running job on another machine.
const MOVE_CARD: &str = "machine-move";

/// The card that asks whether to restart job JOB (named NAME), which runs on ON, on TO: Restart or Keep.
pub fn move_card(job: &str, name: &str, to: &str, on: &str) -> norn::write::cards::NewCard {
    norn::write::cards::NewCard {
        job: None,
        task: None,
        kind: Some(MOVE_CARD.into()),
        title: Some(format!("Restart {name} on {to}? It stops the run on {on}")),
        data: Some(json!({"job": job, "machine": to, "choices": ["restart", "keep"]})),
    }
}

/// `machines/move`: a session's next jobs go to the machine; a waiting job is placed there; a running one is asked
/// about on a card (nothing stops). A machine that can't take it, or a target the hub doesn't hold, is refused.
pub async fn move_to(f: &dyn Host, _: &Caller, p: MoveParams) -> Result<MoveResult, Error> {
    use stjorn::host::JobMoved as Moved;
    let to = p.machine.as_str();
    let exec = f.jobs();
    if let Some(sid) = p.target.strip_prefix("session:") {
        f.agents()
            .find(sid)
            .map_err(|_| invalid("target", format!("no session {sid}")))?;
        exec.prefer(sid, to)
            .await
            .map_err(|e| invalid("machine", e))?;
        return Ok(MoveResult {
            moved: true,
            card: None,
            said: format!("its next jobs go to {}", p.machine),
        });
    }
    let id = p.target.strip_prefix("job:").unwrap_or(&p.target);
    let row = exec
        .get(id)
        .await
        .map_err(|e| invalid("target", e))?
        .ok_or_else(|| invalid("target", format!("no job {id}")))?;
    let moved = exec.move_job(id, to, "user").await.map_err(|e| {
        let at = if e.message().starts_with("no job") {
            "target"
        } else {
            "machine"
        };
        invalid(at, e)
    })?;
    let to = p.machine;
    Ok(match moved {
        Moved::Requeued => MoveResult {
            moved: true,
            card: None,
            said: format!("job {id} waits for {to}"),
        },
        Moved::Same => MoveResult {
            moved: false,
            card: None,
            said: format!("job {id} is on {to} already"),
        },
        Moved::Running(on) => {
            let name = row.name.clone().unwrap_or_else(|| row.argv.join(" "));
            let card = move_card(id, &name, &to, &on);
            let at = clock::wall_secs();
            let made = f
                .writer()
                .db
                .write(
                    urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "machines/move"),
                    move |tx| norn::write::cards::card_create(tx, card, at),
                )
                .await
                .map_err(|e| crate::agents::session::internal(e.to_string()))?;
            f.writer().signals.wrote();
            MoveResult {
                moved: false,
                card: Some(made.to_string()),
                said: format!("{name} runs on {on}: the card asks whether to restart it on {to}"),
            }
        }
    })
}

/// Card CARD was settled: a move card's Restart restarts its job on its machine (Keep leaves it running). What went
/// wrong is the log's; the card is answered either way.
pub async fn card_settled(f: &dyn Host, card: i64) {
    let Ok(Some(c)) = f
        .writer()
        .db
        .read(move |c| norn::read::cards::card(c, card))
        .await
    else {
        return;
    };
    if c.kind.as_deref() != Some(MOVE_CARD) || c.choice.as_deref() != Some("restart") {
        return;
    }
    let data = c.data.unwrap_or_default();
    let (Some(job), Some(to)) = (data["job"].as_str(), data["machine"].as_str()) else {
        return;
    };
    match f.jobs().restart_on(job, to, "user").await {
        Ok(now) => tracing::info!("job {job}: restarted on {to} as job {now}"),
        Err(e) => tracing::warn!("job {job}: not restarted on {to}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(machine: &str, ttl: f64) -> MachineReport {
        MachineReport {
            machine: machine.into(),
            slots: vec![Slot {
                id: "s1".into(),
                holder: None,
                kind: "build".into(),
            }],
            ttl,
        }
    }

    /// Pattern D: pure, the time is an argument.
    #[test]
    fn report_then_expire_after_ttl() {
        let mut reg = Registry::default();
        reg.report(r("desktop", 30.0), 100.0);
        assert_eq!(reg.list().len(), 2);
        assert!(reg.expire(129.9).is_empty());
        assert_eq!(reg.expire(130.0), ["desktop"]);
        assert_eq!(reg.list().len(), 1);
        // a second report replaces the first and moves the expiry
        reg.report(r("laptop", 10.0), 0.0);
        reg.report(r("laptop", 100.0), 5.0);
        assert!(reg.expire(50.0).is_empty());
        assert_eq!(reg.list()[1].machine, "laptop");
    }

    /// [D] pure: a report is a lease; its end is a typed exit, once; a later report grants a new lease.
    #[test]
    fn a_report_is_a_lease_that_ends_in_a_typed_expired_exit() {
        let mut reg = Registry::default();
        assert_eq!(reg.lease("desktop"), None, "never reported");
        reg.report(r("desktop", 30.0), 100.0);
        assert_eq!(reg.lease("desktop"), Some(Lease::Held { until: 130.0 }));
        assert!(reg.expire(129.0).is_empty());
        assert_eq!(reg.lease("desktop"), Some(Lease::Held { until: 130.0 }));
        assert_eq!(reg.expire(131.0), ["desktop"]);
        assert_eq!(reg.lease("desktop"), Some(Lease::Expired { at: 131.0 }));
        assert_eq!(reg.list().len(), 1, "an expired machine is not listed");
        assert!(reg.expire(140.0).is_empty(), "it expires once");
        assert_eq!(reg.lease("desktop"), Some(Lease::Expired { at: 131.0 }));
        reg.report(r("desktop", 30.0), 150.0);
        assert_eq!(reg.lease("desktop"), Some(Lease::Held { until: 180.0 }));
        assert_eq!(reg.list().len(), 2);
        assert_eq!(reg.lease("local"), None, "local holds no lease");
    }

    /// Pattern D: the runners follow `local`, never expire, and a report under a runner's name isn't listed twice.
    #[test]
    fn runners_are_listed_after_local_and_never_expire() {
        let mut reg = Registry::default();
        reg.report(r("desktop", 30.0), 100.0);
        reg.report(r("laptop", 30.0), 100.0);
        assert!(reg.set_runners(vec!["desktop".into(), "cloud-1".into()]));
        assert!(!reg.set_runners(vec!["cloud-1".into(), "desktop".into()]));
        let names =
            |reg: &Registry| -> Vec<String> { reg.list().into_iter().map(|m| m.machine).collect() };
        assert_eq!(names(&reg), ["local", "cloud-1", "desktop", "laptop"]);
        assert_eq!(
            reg.list()[2].slots.len(),
            0,
            "the runner's own entry, not the report"
        );
        assert_eq!(reg.expire(1000.0), ["desktop", "laptop"]);
        assert_eq!(names(&reg), ["local", "cloud-1", "desktop"]);
        assert!(reg.set_runners(vec![]));
        assert_eq!(names(&reg), ["local"]);
    }

    /// Pattern D.
    #[test]
    fn local_never_expires() {
        let mut reg = Registry::default();
        assert!(reg.expire(f64::MAX).is_empty());
        let l = reg.list();
        assert_eq!((l[0].machine.as_str(), l[0].local), (LOCAL, true));
        let slot = Slot {
            id: "local-1".into(),
            holder: Some("job".into()),
            kind: "agent-job".into(),
        };
        assert!(reg.set_local(vec![slot.clone()]));
        assert!(!reg.set_local(vec![slot]));
        assert!(reg.expire(f64::MAX).is_empty());
        assert_eq!(reg.list()[0].slots.len(), 1);
    }

    /// [D] pure: the card a move of a running job opens names the job, where it would go and where it runs, and offers
    /// Restart or Keep (the queue's side: `leidangr`'s `move_on_a_running_job_opens_a_card_and_stops_nothing`).
    #[test]
    fn the_move_card_asks_restart_or_keep() {
        let card = move_card("x1", "make x1", "r2", "r1");
        assert_eq!(
            card.title.as_deref(),
            Some("Restart make x1 on r2? It stops the run on r1")
        );
        assert_eq!(
            card.data.unwrap(),
            serde_json::json!({"job": "x1", "machine": "r2", "choices": ["restart", "keep"]})
        );
    }
}
