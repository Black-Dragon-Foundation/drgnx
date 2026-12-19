//! `serve`'s side of the memory ladder (job-sizing design §5.5): the readings it gives [`forseti::ladder::step`], and the
//! step's action carried out on the attempts (a pause, an eviction, a kill).

use super::{Next, Serve, jobexec, note, now_s};
use forseti::classify::infra;
use forseti::safety::Level;
use forseti::{Action, MachineRole};
use std::io::Write;
use stund::Instant;

impl<W: Write + 'static> Serve<W> {
    /// The hub's live switches for a light runner, from the next admission on: jobs may start on battery, the
    /// laptop-only mode ends at HEAVY_UNTIL, the per-job memory ceiling. Any other runner keeps its own rules.
    pub(super) fn rules(
        &mut self,
        battery_ok: bool,
        heavy_until: Option<u64>,
        max_job_mib: Option<u64>,
    ) -> Next {
        if !self.cfg.light {
            annall::eline!("sleipnir serve: rules are a light runner's: ignored here");
            return Next::Go;
        }
        let next = self
            .limits
            .with_battery_ok(battery_ok)
            .with_heavy_until(heavy_until)
            .with_max_job_mib(max_job_mib);
        match next {
            Ok(l) => self.limits = l,
            Err(e) => annall::eline!("sleipnir serve: rules refused: {e}"),
        }
        Next::Go
    }

    /// The hub's `machine` frame: the machine's ROLE and its resolved SIZING table (the hub sends it before its `hello` and
    /// at each change). The limits for the role, the reserves and the ceiling are read here (a few `/proc` reads, once
    /// per change) and are the new state in one step (limits, sizing). After the hello, the pool writes the jobs' slice
    /// `memory.max` once and the hub is told the ceiling when it changed; before it, `hello-ok` carries the ceiling.
    /// `serve` is the one reader of the keys.
    pub(super) fn machine(
        &mut self,
        b: &saman::Blocking,
        role: forseti::MachineRole,
        sizing: forseti::SizingSettings,
    ) -> Next {
        let (limits, ceiling) = match self.ctx().limits_for(b, role, &sizing) {
            Ok(l) => l,
            Err(e) => {
                annall::eline!("sleipnir serve: the machine frame is refused: {e}");
                return Next::Go;
            }
        };
        self.limits = limits;
        self.sizing = sizing;
        if !self.hello || ceiling == 0 || ceiling == self.ceiling_told {
            return Next::Go;
        }
        self.ceiling_told = ceiling;
        self.pool_write(super::pool::Order::WorkMax { mib: ceiling }, |_| {});
        self.send(&crate::proto::Frame::Ceiling { mib: ceiling })
    }

    /// The runner-wide ladder on our slice tree: tight stops admissions; at pressure and danger the scheduler
    /// holding the most memory pauses a build, then evicts (dedicated) or kills our newest (workstation), writing the
    /// reason first. One step, then a settle ([`forseti::ladder::step`]). The hub's health canary is never a candidate.
    /// EVENT: the kernel's own pressure level at the read, on a platform that has one (a Mac): it sets the level, and
    /// evicts rather than kills. The pauses, resumes and kills run on the control class.
    pub(super) fn ladder(
        &mut self,
        b: &saman::Blocking,
        m: &forseti::MachineState,
        event: Option<Level>,
    ) {
        let now = now_s();
        let fall_mib_s = match self
            .last_avail
            .replace((Instant::now(), m.mem_available_mib))
        {
            Some((at, was)) if at.elapsed().as_millis() > 0 => {
                (was as f64 - m.mem_available_mib as f64) * 1000.0 / at.elapsed().as_millis() as f64
            }
            _ => 0.0,
        };
        let psi3 = |v: f64| forseti::Psi3 {
            avg10: v,
            avg60: v,
            avg300: v,
        };
        let signals = forseti::Signals {
            some: psi3(m.psi.mem_some10),
            full: forseti::Psi3::default(),
            app_some: m.psi.app_mem_some10.map(psi3),
            fall_mib_s,
            platform: event,
            over_high_s: None,
        };
        // the hub's health canary is never weighed: it frees nothing, and its end would fail the runner's check
        let canary = |job: &str| {
            self.live
                .values()
                .any(|l| l.meta.r.job == job && l.meta.spec.kind == forseti::Kind::Canary)
        };
        // an attempt whose kill reason is written is on its way out (its slice stops, which can take half a minute): the
        // step on it is showing, so it is never picked again (each pick is a `podman kill` on the control class, and the
        // calls of one machine under pressure pile up there)
        let stopping = |job: &str| {
            self.live.values().any(|l| {
                l.meta.r.job == job && eitri::fs::present(b, l.dir.join(jobexec::KILL_REASON))
            })
        };
        let jobs: Vec<forseti::LadderJob> = m
            .running
            .iter()
            .filter(|rj| !canary(&rj.id.0) && !stopping(&rj.id.0))
            .map(|rj| forseti::LadderJob {
                job: rj.clone(),
                grew_mib: rj.current_mib.saturating_sub(rj.reserve_mib),
                evictions: 0,
                paused: self.paused.contains(&rj.id.0),
                user_paused: self.by_user(b, &rj.id.0),
            })
            .collect();
        let (state, out) = forseti::ladder::step(
            &self.ladder_state,
            &forseti::LadderIn {
                m,
                limits: &self.limits,
                s: &self.sizing,
                signals,
                jobs: &jobs,
                now,
            },
        );
        self.ladder_state = state;
        let level = match event {
            Some(e) => e.max(out.level),
            None => out.level,
        };
        // the ladder's own stop needs the pressure and a short memory ([`forseti::ladder::step`]); the platform's event
        // (a Mac's memory-pressure level) is a memory fact, held for no time
        self.stop_admitting = out.stop_admitting || event.is_some_and(|e| e >= Level::Tight);
        // paused builds go on one per tick, the oldest first, after three calm ticks in a row
        let calm = forseti::calm(level, m, &self.limits);
        // (a job frozen for other programs' load is not one of them: only the hub's `thaw` lets it go)
        let mut builds: Vec<String> = self
            .paused
            .iter()
            .filter(|p| !self.load_frozen.contains(p))
            .cloned()
            .collect();
        let resumed = self.resume.step(calm, &mut builds);
        self.paused
            .retain(|p| self.load_frozen.contains(p) || builds.contains(p));
        if let Some(id) = resumed {
            self.unpause_call(&id);
        }
        if !forseti::ladder_acts(&self.scheduler, &m.running, &m.others) {
            return;
        }
        let cause = out.detail.as_ref().map(|d| d.text()).unwrap_or_default();
        if let Some((a, why)) = out.act {
            let a = match a {
                Action::Kill(id) if event.is_some() => Action::Evict(id),
                a => a,
            };
            let (id, reason) = match &a {
                Action::Evict(id) => (id, jobexec::EVICTED.to_string()),
                Action::Kill(id) => (id, format!("infra: {}", infra::KILLED)),
                // a long build pauses (dedicated only); it is disturbed, so its red is suspect. A job frozen for another
                // program's load (on a workstation too: our jobs give way) keeps its time box running: the mark tells
                // job-exec to end it `external-load` there.
                Action::Pause(id)
                    if self.limits.role == MachineRole::Dedicated
                        || matches!(why, forseti::LadderWhy::ExternalLoad { .. }) =>
                {
                    let mut load = None;
                    if let forseti::LadderWhy::ExternalLoad {
                        available_mib,
                        floor_mib,
                        ours_mib,
                        others_mib,
                    } = &why
                    {
                        annall::eline!(
                            "sleipnir serve: the ladder at {level:?}: {why:?}, froze {} by {cause}",
                            id.0
                        );
                        if let Some(l) = self.live.values().find(|l| l.meta.r.job == id.0) {
                            let numbers = [*available_mib, *floor_mib, *ours_mib, *others_mib];
                            note("frozen mark", jobexec::frozen_for_load(b, &l.dir, numbers));
                        }
                        load = Some((*available_mib, *floor_mib, *ours_mib, *others_mib));
                    }
                    self.pause(&id.0, load, None);
                    return;
                }
                Action::Pause(_) | Action::StopAdmitting => return,
            };
            if let Some(l) = self.live.values().find(|l| l.meta.r.job == id.0) {
                annall::eline!(
                    "sleipnir serve: the ladder at {level:?}: {reason} {} by {cause}",
                    id.0
                );
                let evicted: fn(&saman::Blocking, &std::path::Path) =
                    |b, d| note("evicted mark", jobexec::disturbed(b, d, "evicted"));
                let first = matches!(a, Action::Evict(_)).then_some(evicted);
                let (dir, job) = (l.dir.clone(), l.meta.r.job.clone());
                self.kill(None, first, &dir, &job, &reason);
            }
        }
    }
}
