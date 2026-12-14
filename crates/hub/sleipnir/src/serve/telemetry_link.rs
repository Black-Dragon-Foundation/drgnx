//! `serve`'s side of the resource telemetry (Task 38; `docs/develop/sleipnir.md`, "Resource telemetry"): the sampler's
//! thread ([`super::telemetry::spawn`]) started at the first hello, what it samples told to it every second, the
//! hub's `telemetry-watch`, `telemetry-unwatch` and `telemetry-range` handed to it, and the markers `serve` leaves on
//! its timeline.

use super::telemetry::{self, Cmd, Engine, Rates, Target};
use super::{Event, Next, Serve, calls, now_s, work};
use crate::proto::Frame;
use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

/// How often what the sampler reads is told to it.
const PUSH_EVERY: Duration = Duration::from_secs(1);

impl<W: Write + 'static> Serve<W> {
    /// Starts the sampler's thread, once, on a platform that has the files to read; the frames it makes come back to
    /// the loop as events.
    pub(super) fn telemetry_start(&mut self, b: &saman::Blocking) {
        if self.telemetry.is_some() {
            return;
        }
        let Some(events) = self.events.clone() else {
            return;
        };
        let Some((roots, gpu)) = self.platform.telemetry_source(b) else {
            return;
        };
        let rates = rates_in(b, &self.cfg.root);
        let engine = Engine::new(roots, rates, &self.cfg.root.join("telemetry"), gpu);
        let emit = move |f: Frame| drop(events.send(Event::Telemetry(f)));
        match telemetry::spawn(engine, emit) {
            Ok(tx) => {
                self.telemetry = Some(tx);
                self.telemetry_rates = rates;
            }
            Err(e) => annall::eline!("sleipnir serve: telemetry: {e}"),
        }
    }

    /// The thread is told CMD (nothing when there is none: a platform without the files).
    pub(super) fn telemetry_cmd(&self, cmd: Cmd) {
        if let Some(tx) = &self.telemetry {
            drop(tx.send(cmd));
        }
    }

    /// The hub's watch, unwatch or range frame.
    pub(super) fn telemetry_frame(&mut self, f: Frame) -> Next {
        match f {
            Frame::TelemetryWatch {
                id,
                level,
                ids,
                every_ms,
            } => self.telemetry_cmd(Cmd::Watch {
                id,
                level,
                ids,
                every_ms,
            }),
            Frame::TelemetryUnwatch { id } => self.telemetry_cmd(Cmd::Unwatch(id)),
            Frame::TelemetryRange { id, range } => {
                if self.telemetry.is_some() {
                    self.telemetry_cmd(Cmd::Range { id, range });
                } else {
                    // nothing to read here: an empty history, not silence
                    return self.send(&Frame::TelemetryRanged {
                        id,
                        ranged: Default::default(),
                    });
                }
            }
            _ => {}
        }
        Next::Go
    }

    /// A moment on the timeline: JOB (or a slot) KIND, with DETAIL.
    pub(super) fn mark(&self, id: &str, kind: &str, detail: &str) {
        self.telemetry_cmd(Cmd::Mark(crate::proto::telemetry::Marker {
            at_ms: telemetry::now_ms(),
            id: id.to_string(),
            kind: kind.to_string(),
            detail: detail.to_string(),
        }));
    }

    /// Every second: the rates in `runner.conf`, and what to sample: each running job's cgroup and reservation, each
    /// slot the jobs are on, and admission's headroom line (read on the sample class; one read at a time).
    pub(super) fn telemetry_push(&mut self) {
        if self.telemetry.is_none()
            || self
                .telemetry_pushed
                .is_some_and(|t| t.elapsed() < PUSH_EVERY)
            || self.running("telemetry")
        {
            return;
        }
        self.telemetry_pushed = Some(stund::Instant::now());
        let (ctx, started) = (self.ctx(), self.started());
        self.call(
            &calls::SAMPLE,
            "telemetry",
            None,
            move |b| {
                let rates = rates_in(b, &ctx.cfg.root);
                let jobs = work::running_of(
                    &started,
                    |id| ctx.platform.current_mib(b, id),
                    |m| work::peak_told(b, &ctx.cfg.root, m),
                );
                let mut targets = Vec::new();
                let mut slots: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for m in &started {
                    let id = &m.r.job;
                    if let Some(cgroup) = ctx.platform.job_cgroup(b, id) {
                        targets.push(Target::job(id, cgroup));
                    }
                    if let Some(s) = &m.slot {
                        slots.entry(s.clone()).or_default().push(id.clone());
                    }
                }
                for (slot, members) in slots {
                    targets.push(Target::slot(&slot, None, members));
                }
                for r in &jobs {
                    targets.push(Target::reservation(&r.id.0, r.reserve_mib, r.current_mib));
                }
                let headroom = ctx
                    .platform
                    .machine(b, now_s(), &ctx.limits)
                    .ok()
                    .map(|mut m| {
                        m.running = jobs;
                        telemetry::headroom_mib(&m, &ctx.limits)
                    });
                (rates, targets, headroom)
            },
            |s, _b, done| {
                match done {
                    Ok((rates, targets, headroom)) => {
                        if rates != s.telemetry_rates {
                            s.telemetry_rates = rates;
                            s.telemetry_cmd(Cmd::Rates(rates));
                        }
                        s.telemetry_cmd(Cmd::Targets(targets, headroom));
                    }
                    Err(e) => annall::eline!("sleipnir serve: telemetry's targets: {e}"),
                }
                Next::Go
            },
        );
    }
}

/// The rates in ROOT's `runner.conf` now (its `[telemetry]` table; the defaults without one).
fn rates_in(b: &saman::Blocking, root: &std::path::Path) -> Rates {
    eitri::read_string(
        b,
        std::path::Path::new(&root.join("runner.conf")),
        eitri::SMALL_FILE,
    )
    .map(|t| Rates::parse(&t))
    .unwrap_or_default()
}
