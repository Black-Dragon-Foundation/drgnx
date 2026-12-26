use super::super::link;
use super::*;

/// One effect of one job, as the store's outbox holds it: what [`Queue::carry_one`] carries out.
struct JobEffect<'a> {
    id: &'a str,
    e: jb::Effect,
}

/// How a job ended on a runner, as its `finished` frame says: the test input of [`Queue::ended_on_runner_in`].
#[cfg(test)]
pub(super) struct Ending {
    pub(super) verdict: forseti::Verdict,
    pub(super) failure: Option<jb::Failure>,
}

impl Queue {
    /// Carries out what the store's transitions caused (FX): an end goes to the artifact index and the checks, the
    /// maps of its attempts go, and the job layer hears it (OUT), unless its caller tells it itself (TOLD: a job here
    /// ends only at its exit, which the job layer tells); a cancel goes to the attempt's runner; a forgotten attempt
    /// leaves every map keyed by it. A unit here is stopped by the job layer: the kill effect reaches it as an outcome.
    pub(super) fn carry(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        fx: Vec<(String, jb::Effect)>,
        told: Option<&str>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        for (id, e) in fx {
            // the effect is in the store's outbox since the commit that caused it: carried out, it is acknowledged
            let carried = e.clone();
            self.carry_one(b, st, JobEffect { id: &id, e }, told, now, out);
            if let Err(err) = st.store.settle(&id, &carried) {
                tracing::warn!(
                    "runners: job {id}: its effect is not acknowledged: {}",
                    err.message()
                );
            }
        }
    }

    /// One effect E of job ID ([`Queue::carry`]).
    fn carry_one(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        je: JobEffect<'_>,
        told: Option<&str>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let JobEffect { id, e } = je;
        match e {
            jb::Effect::Ended(v) => {
                st.attempts.forget(id);
                st.refresh_routes(id);
                Self::put_attempts(st, id);
                st.on.remove(id);
                self.drop_rows(st, id);
                // a build's copies hear its end; every copy it wanted lets it go
                self.job_ended_copies(b, st, id, now);
                // what the job held or needed on each runner may go now
                Self::send_pins_all(st);
                if told == Some(id) {
                    return;
                }
                let (Some(attempt), Some(phase)) = (st.store.attempt(id), st.store.phase(id))
                else {
                    return;
                };
                let result = phase
                    .ended()
                    .map_or_else(|| json!({"verdict": v}), Self::end_result);
                out.push(Outcome::Done {
                    id: id.to_string(),
                    attempt,
                    result,
                    shared: None,
                    machine: None,
                    back: None,
                });
            }
            jb::Effect::Cancel { .. } => {
                let effects = st.attempts.step(
                    now,
                    AEvent::Cancel {
                        job: id.to_string(),
                    },
                );
                self.apply(b, st, effects, now, out);
                Self::put_attempts(st, id);
            }
            // the unit's process is the job layer's: it kills it, whoever asked (a told stop is still a kill to carry out)
            jb::Effect::Kill => out.push(Outcome::Kill { id: id.to_string() }),
            // the freezer follows the store: the job's unit here (the job layer freezes and thaws it), a `thaw` frame to a
            // runner (a runner froze its attempt before it said so, and never thaws it by itself)
            jb::Effect::Freeze { .. } => out.push(Outcome::Freeze {
                id: id.to_string(),
                frozen: true,
            }),
            jb::Effect::Thaw {
                site: jb::Site::Local,
                ..
            } => out.push(Outcome::Freeze {
                id: id.to_string(),
                frozen: false,
            }),
            jb::Effect::Thaw {
                site: jb::Site::Runner(runner),
                attempt,
            } => {
                let Some(held) = st.attempts.attempt(id, attempt) else {
                    return;
                };
                let r = JobRef {
                    job: id.to_string(),
                    attempt,
                    nonce: held.nonce,
                };
                if let Some(rn) = st.runners.get(&runner) {
                    rn.session.send(Frame::Thaw { r });
                }
            }
            // `jobs pause` of a job on a runner: the runner freezes the attempt and answers with `froze`
            jb::Effect::FreezeAsk {
                runner,
                attempt,
                by,
            } => {
                let Some(held) = st.attempts.attempt(id, attempt) else {
                    return;
                };
                let r = JobRef {
                    job: id.to_string(),
                    attempt,
                    nonce: held.nonce,
                };
                if let Some(rn) = st.runners.get(&runner) {
                    rn.session.send(Frame::Freeze { r, by });
                }
            }
            jb::Effect::Forget { attempt } => self.forget(b, st, id, attempt),
        }
    }

    /// The start of job ID's attempt on SITE is out (launched here, offered to a runner): a job still `Starting` there is
    /// running here or offered there ([`jb::Event::Started`]; a launch here usually got there first, with its process),
    /// and the start is acknowledged ([`Queue::started_ack`]). A job no longer starting there (stopped, ended meanwhile)
    /// changes phase no more.
    pub(super) fn started_in(&self, b: &saman::Blocking, st: &mut Core, id: &str, site: &jb::Site) {
        let starting = st
            .store
            .live_job(id)
            .is_some_and(|j| matches!(&j.phase, Phase::Starting { site: s, .. } if s == site));
        if starting {
            let now = crate::clock::wall_secs() as u64;
            let fx = st.apply(id, jb::Event::Started, now);
            let mut out = vec![];
            self.carry(b, st, fx, None, now, &mut out);
            st.outbox.append(&mut out);
        }
        Self::started_ack(st, id, site);
    }

    /// The start of job ID's current attempt was carried out (launched here, offered to a runner): acknowledged in the
    /// store's outbox, so a restart finds no start it must call lost.
    pub(super) fn started_ack(st: &mut Core, id: &str, site: &jb::Site) {
        let Some(attempt) = st.store.attempt(id) else {
            return;
        };
        if let Err(e) = st.store.settle_start(id, attempt, site) {
            tracing::warn!(
                "runners: job {id}: its start is not acknowledged: {}",
                e.message()
            );
        }
    }

    /// Attempt ATTEMPT of job ID left its job (requeued, or the job ended): what the queue kept for it goes. The
    /// attempt protocol keeps a requeued attempt, whose late result is kept as that attempt's. A job that goes back to the
    /// queue, for whatever reason, keeps this attempt's log apart ([`Queue::keep_log`]); a job that ended keeps its `log`.
    fn forget(&self, b: &saman::Blocking, st: &mut Core, id: &str, attempt: u32) {
        let key = (id.to_string(), attempt);
        if let Some(bundle) = st.syncs.remove(&key).and_then(|s| s.bundle) {
            bundle.end(b);
        }
        st.keyed.remove(&key);
        st.on.remove(id);
        self.redactors().remove(&key);
        // what was leased for the job goes with its attempt; the next one asks again
        self.keys.leases(|l| l.release(id));
        if st.job(id).is_some_and(|j| j.phase.queued()) {
            self.keep_log(st, id, attempt);
        }
    }

    /// Job ID's `log` is attempt ATTEMPT's, which ran its last: it becomes `log.<attempt>`, with its times, so the next
    /// attempt's log starts empty. The file thread does it before it hands on what this turn gives the job layer (the next
    /// start of the job here among it). An attempt that wrote nothing has no log, and a second call finds none.
    fn keep_log(&self, st: &mut Core, id: &str, attempt: u32) {
        let dir = self.exec_root.join(id);
        let work = move |b: &saman::Blocking| {
            let (log, kept) = (dir.join("log"), dir.join(format!("log.{attempt}")));
            let times = (link::times_file(&log), link::times_file(&kept));
            for (from, to) in [times, (log, kept)] {
                match eitri::fs::rename(b, &from, &to) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        tracing::warn!("runners: {} is not kept: {e}", to.display());
                    }
                    _ => {}
                }
            }
        };
        Self::file_effect(st, "a requeued attempt's log kept", work, None);
    }

    /// The result the job layer is told of END, an end the store gave (a runner's verdict is told with its own
    /// result): its verdict (a consumer whose input can't be made names it in its refusal).
    fn end_result(end: &End) -> Value {
        json!({ "verdict": end.verdict })
    }

    /// The hub started again at NOW (its restart story, read from the store): the attempt protocol gets back the
    /// attempts the store kept, every one still open detached until its runner's `hello`, and of a job that ended only the
    /// late ones, which that `hello` stops; every live job takes the
    /// store's restart (FOUND says what the kernel has of each job's process here: the adopted run on, the rest end). What
    /// ended goes to the job layer. A second call changes nothing.
    pub(super) fn restart_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        found: &dyn Fn(&jb::Job) -> jb::Found,
        now: u64,
    ) -> Vec<Outcome> {
        let mut out = vec![];
        if st.attempts.attempts().next().is_none() {
            for (job, n, a) in st.store.attempt_rows() {
                let Some(j) = st.job(&job) else {
                    // of a job that ended only a late attempt counts still: its runner may run it, and the hello stops it
                    if a.state == attempts::AttemptState::Requeued {
                        st.attempts.restore(&job, n, a, false, false, false);
                    }
                    continue;
                };
                let current = j.attempt == n;
                let stopping = matches!(j.phase, Phase::Stopping { .. });
                st.attempts
                    .restore(&job, n, a, current, j.spec.restartable, stopping);
            }
            let effects = st.attempts.step(now, AEvent::HubRestarted);
            self.apply(b, st, effects, now, &mut out);
        }
        // what the store's last commits caused and never had acknowledged: carried out again (each effect is idempotent),
        // and a start that may have run is never run again (the restart below takes its job as it finds it)
        let replay = st.store.replay();
        for (job, attempt, site) in &replay.lost {
            tracing::warn!(
                "runners: job {job}: its start of attempt {attempt} on {site} may have run: not started again"
            );
        }
        self.carry(b, st, replay.effects, None, now, &mut out);
        let ctx = st.ctx_local(now);
        match st.store.restart(found, &ctx) {
            Ok(fx) => self.carry(b, st, fx, None, now, &mut out),
            Err(e) => tracing::warn!("runners: the job store's restart: {}", e.message()),
        }
        self.requeue_unmade(b, st, now, &mut out);
        self.rebuild_on(st, now);
        // the artifact copies' restart story follows their jobs' (spec §12)
        self.copies_restart(b, st, now);
        let jobs: BTreeSet<String> = st
            .attempts
            .attempts()
            .map(|((j, _), _)| j.clone())
            .collect();
        // the table is the queue's one, whichever state wrote a row: a job with no attempt now has no route
        st.routes.keep_jobs(&jobs);
        for j in jobs {
            st.refresh_routes(&j);
            Self::put_attempts(st, &j);
        }
        st.ask_place();
        out
    }

    /// A job still on a runner whose current attempt is `requeued`: the hub ended between that decision and the job's
    /// requeue (a job that selects rows is requeued after the file thread has read the lost attempt's log). No event
    /// moves such an attempt again, so the requeue is carried out here, and its rows are read from the log as before.
    fn requeue_unmade(&self, b: &saman::Blocking, st: &mut Core, now: u64, out: &mut Vec<Outcome>) {
        let unmade: Vec<(String, u32)> = st
            .attempts
            .attempts()
            .filter(|(_, a)| a.state == attempts::AttemptState::Requeued)
            .map(|(key, _)| key.clone())
            .collect();
        let effects = unmade
            .into_iter()
            .filter(|(job, n)| {
                st.job(job).is_some_and(|j| {
                    j.attempt == *n
                        && j.phase.runner().is_some()
                        && j.phase.ended().is_none()
                        && !j.phase.queued()
                })
            })
            .map(|(job, _)| Effect::Requeue {
                job,
                reason: attempts::RUNNER_LOST.to_string(),
            })
            .collect();
        self.apply(b, st, effects, now, out);
    }

    /// The jobs on runners as backfill and the machine lines count them, read again from the store after a restart (F16): an
    /// attempt a runner still holds is adopted at its hello, and its room is what its placing kept on the job
    /// ([`jb::Room`]). One already counted stays as it is.
    fn rebuild_on(&self, st: &mut Core, now: u64) {
        for j in st.store.live_all_arcs() {
            if j.phase.runner().is_none() {
                continue;
            }
            if st.on.contains_key(&j.id) {
                continue;
            }
            let room = j.room.unwrap_or(jb::Room {
                reserve_mib: j.spec.mem_mib.min,
                cores: j.spec.cores.min,
                expected_s: st
                    .settings_of(j.phase.runner().unwrap_or(LOCAL), None)
                    .history
                    .default_minutes
                    * 60.0,
                since: now,
                priority: j.own,
            });
            st.on.insert(
                j.id.clone(),
                OnMachine {
                    since: room.since,
                    expected_s: room.expected_s,
                    need_mib: room.reserve_mib,
                    cores: room.cores,
                    in_place: false,
                },
            );
        }
    }

    /// A job that runs here since before a hub restart (its unit adopted): it counts against this machine's room until
    /// it ends, with the room its placing kept on the store. One the store doesn't hold as running here (it never knew
    /// it) enters as running here, holding a small room (512 MiB, one core) from NOW.
    pub(super) fn adopt_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        own: Priority,
        now: u64,
    ) {
        if st.job(id).is_some_and(|j| j.phase.here()) {
            return;
        }
        let s = Submit {
            id: id.into(),
            session: None,
            own,
            spec: blank_spec(id),
            place: Placement::default(),
            pending: None,
            inputs: None,
        };
        let ctx = st.ctx_local(now);
        let entered = st
            .store
            .submit(new_job(b, &s, now), &ctx)
            .and_then(|_| {
                st.store.apply(
                    id,
                    jb::Event::Placed {
                        site: Site::Local,
                        attempt: 1,
                        room: Some(jb::Room {
                            reserve_mib: 512,
                            cores: 1,
                            expected_s: st.settings_of(LOCAL, None).history.default_minutes * 60.0,
                            since: now,
                            priority: own,
                        }),
                    },
                    &ctx,
                )
            })
            // its process runs already: started
            .and_then(|_| st.store.apply(id, jb::Event::Started, &ctx));
        if let Err(e) = entered {
            tracing::warn!("runners: job {id}: not adopted: {}", e.message());
        }
    }

    /// The user's server S enters the job store running here at NOW ([`jb::Store::serve`]): it takes no room and is
    /// never placed; a stop, its end and a restart are the store's, as any job's. A container server on a machine
    /// without podman is refused, by placement's rule ([`Self::no_podman_here`]).
    pub(super) fn serve_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        s: Submit,
        now: u64,
    ) -> villa::Result<()> {
        if let Some((why, class)) = Self::no_podman_here(st, &s.spec) {
            return Err(villa::Error::invalid(jb::render::refusal(&refusal(
                LOCAL, why, class, None,
            ))));
        }
        let ctx = st.ctx_local(now);
        let fx = st.store.serve(new_job(b, &s, now), &ctx)?;
        let mut out = vec![];
        self.carry(b, st, fx, Some(&s.id), now, &mut out);
        st.outbox.extend(out);
        Ok(())
    }

    /// Job ID's attempt here ended as E says (its verdict, its exit code and its rows, as a runner's `finished` frame
    /// gives them): the one end every job takes, here or on a runner. The store's end with the passes of the units that
    /// passed, its history row (a pass or a red is this machine's history, as a runner's is) and, for the job layer, the
    /// effect that tells it. Call it before [`Queue::release`]. The job's end as the store keeps it, which the job
    /// layer's row says (a stopped job's verdict is its stop's); none for a job the store doesn't hold.
    pub(super) fn ended_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        e: Exited,
        now: u64,
    ) -> Option<End> {
        if let Some(j) = st.job(id).filter(|j| j.phase.here()) {
            let mut result = e.result();
            let rows = st.keep_counts(id, &result);
            st.apply(id, jb::Event::Exited(e.exit), now);
            let mut ev = Self::evidence_of(st, id, &mut result, None);
            ev.rows = rows;
            ev.failure = e.failure.clone();
            ev.cache = e.cache;
            let fx = st.apply_ended(id, e.verdict.clone(), &ev, None, now);
            let mut out = vec![];
            self.carry(b, st, fx, Some(id), now, &mut out);
            st.outbox.extend(out);
            if j.kind != jb::Kind::Server
                && matches!(e.verdict, forseti::Verdict::Pass | forseti::Verdict::Red)
            {
                self.record_run(st, &j.spec, LOCAL, &result, now);
            }
        }
        st.store.phase(id)?.ended().cloned()
    }

    /// Tests of the job layer: job ID ended on RUNNER with VERDICT at NOW, as the store has it when a runner's `finished`
    /// frame came (what the job layer is told of it is the test's to say, [`crate::exec::Inner::outcomes`]).
    #[cfg(test)]
    pub(super) fn ended_on_runner_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        runner: &str,
        end: Ending,
        now: u64,
    ) {
        let Ending { verdict, failure } = end;
        let mut fx = st.apply(
            id,
            jb::Event::Placed {
                site: jb::Site::Runner(runner.into()),
                attempt: 1,
                room: None,
            },
            now,
        );
        fx.extend(st.apply(
            id,
            jb::Event::Verdict {
                attempt: verdict.clone(),
                verdict,
                ran_on: None,
                failure,
                cache: None,
                phases: vec![],
            },
            now,
        ));
        let mut out = vec![];
        self.carry(b, st, fx, Some(id), now, &mut out);
    }

    /// Job ID's process started here (P: what the hub finds it by after a restart, and stops it by): the store's, beside
    /// its phase, so no folder keeps it.
    pub(super) fn launched_in(&self, st: &mut Core, id: &str, p: jb::Proc) -> villa::Result<()> {
        let ctx = st.ctx_for(crate::clock::wall_secs() as u64, id);
        st.store.apply(id, jb::Event::Launched(p), &ctx).map(|_| ())
    }

    /// Job ID's process here exited, or it never started (its slot dropped): its room goes with the store's end. One
    /// that left without a verdict ([`Queue::ran_here`]: stopped, timed out, never started) ends cancelled for the
    /// jobs that need it; one still queued is stopped.
    pub(super) fn release_in(&self, b: &saman::Blocking, st: &mut Core, id: &str) {
        let now = crate::clock::wall_secs() as u64;
        // a start that went no further (the launch failed) is carried out too: nothing to call lost at a restart
        Self::started_ack(st, id, &jb::Site::Local);
        let fx = match st.job(id).map(|j| j.phase) {
            Some(p) if p.here() => {
                st.apply(id, jb::Event::verdict(forseti::Verdict::Cancelled), now)
            }
            Some(p) if p.queued() => st.apply(
                id,
                jb::Event::Stop(jb::Stop {
                    by: "the hub".into(),
                    at: now,
                }),
                now,
            ),
            _ => vec![],
        };
        let mut out = vec![];
        self.carry(b, st, fx, Some(id), now, &mut out);
        st.outbox.extend(out);
    }

    /// The user's (BY's) stop of job ID at NOW, wherever it is: its phase after (ended cancelled when it was queued,
    /// stopping where an attempt runs: its runner is told, and a unit here is the job layer's to stop). A job the store
    /// doesn't hold, or that has ended, is refused, saying so. The caller records the job's own end when it ended here; what
    /// else ended (a job that needs it) goes to the job layer at the next tick.
    pub(super) fn stop_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        by: &str,
        now: u64,
    ) -> villa::Result<Phase> {
        self.stop_told(b, st, id, by.into(), Some(id), now)
    }

    /// [`Queue::stop_in`]; the job layer hears every end but that of the job TOLD, whose caller records it.
    pub(super) fn stop_told(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        by: jb::By,
        told: Option<&str>,
        now: u64,
    ) -> villa::Result<Phase> {
        let was = st
            .store
            .phase(id)
            .ok_or_else(|| villa::Error::not_found(format!("no job {id} in the queue")))?;
        if was.ended().is_some() {
            return Err(villa::Error::invalid(format!(
                "job {id} has ended: {}",
                jb::render::phase(&was)
            )));
        }
        let stop = jb::Stop { by, at: now };
        let ctx = st.ctx_for(now, id);
        let fx = st.store.apply(id, jb::Event::Stop(stop), &ctx)?;
        let mut out = vec![];
        self.carry(b, st, fx, told, now, &mut out);
        st.outbox.extend(out);
        let phase = st
            .store
            .phase(id)
            .ok_or_else(|| villa::Error::not_found(format!("no job {id} in the queue")))?;
        st.ask_place();
        Ok(phase)
    }

    /// Stops the jobs whose tree does not compile by the word of another stage of their check, after the commit that says it
    /// (`job::check::early_stops`). One that ended meanwhile has its own end. Nobody waits for these stops, so the job layer
    /// hears each end from here: else a job that never started would have no record of its end.
    pub(super) fn stop_early(&self, b: &saman::Blocking, st: &mut Core, now: u64) {
        for (id, by) in st.store.early_stops() {
            if st.job(&id).is_none_or(|j| j.phase.ended().is_some()) {
                continue;
            }
            if let Err(e) = self.stop_told(b, st, &id, by, None, now) {
                tracing::warn!(
                    "runners: job {id} goes on, its stop failed: {}",
                    e.message()
                );
            }
        }
    }

    /// The cloud machine of RUNNER is gone (the sweeper ended it, or the cap did): its open attempts requeue at once,
    /// or end lost when they can't be restarted. Only the test door (`hand`) calls it.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn cloud_gone_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        now: u64,
    ) -> Vec<Outcome> {
        let effects = st.attempts.step(
            now,
            AEvent::CloudGone {
                runner: runner.into(),
            },
        );
        let mut out = vec![];
        self.apply(b, st, effects, now, &mut out);
        out
    }

    /// `jobs pause` of job ID by BY: one transition of the job store ([`jb::Event::Paused`]); the job's phase after.
    pub(super) fn pause_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        by: &str,
        now: u64,
    ) -> villa::Result<Phase> {
        self.user_event(b, st, id, jb::Event::Paused { by: by.to_string() }, now)
    }

    /// `jobs resume` of job ID ([`jb::Event::Resumed`]); the job's phase after.
    pub(super) fn resume_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        now: u64,
    ) -> villa::Result<Phase> {
        self.user_event(b, st, id, jb::Event::Resumed, now)
    }

    /// The user's event EV for job ID through the store's one writer, its effects carried out.
    fn user_event(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        ev: jb::Event,
        now: u64,
    ) -> villa::Result<Phase> {
        if !st.store.holds(id) {
            return Err(villa::Error::not_found(format!("no job {id} in the queue")));
        }
        let ctx = st.ctx_for(now, id);
        let fx = st.store.apply(id, ev, &ctx)?;
        let mut out = vec![];
        self.carry(b, st, fx, Some(id), now, &mut out);
        st.outbox.extend(out);
        st.ask_place();
        st.store
            .phase(id)
            .ok_or_else(|| villa::Error::not_found(format!("no job {id} in the queue")))
    }

    /// `jobs priority`: the scheduler's priority of every live job in IDS is NUMBER (a running job keeps its attempt; only
    /// the order of the queue changes). The ids that changed.
    pub(super) fn reprioritize_in(&self, st: &mut Core, ids: &[String], number: u8) -> Vec<String> {
        let to = Priority::from_number(number);
        ids.iter()
            .filter(|id| self.set_own_in(st, id, to))
            .cloned()
            .collect()
    }

    /// The one writer of a job's live priority (`own`), for `jobs priority`, a bump and a joining check's raise alike:
    /// live job ID goes to TO, and the queue is asked to place again at once (an event; a running job keeps its attempt,
    /// the allocator reads the new priority). The start's `asked_priority` is never rewritten. False when ID is not a
    /// live job of the queue, or the store refused the write (logged).
    pub(super) fn set_own_in(&self, st: &mut Core, id: &str, to: Priority) -> bool {
        let live = st.job(id).is_some_and(|j| j.phase.ended().is_none());
        if !live {
            return false;
        }
        if let Err(e) = st.store.edit(id, |j| j.own = to) {
            tracing::warn!("runners: job {id}: {}", e.message());
            return false;
        }
        st.ask_place();
        true
    }

    /// The ids of the live jobs of the check tagged TAG.
    pub(super) fn tagged_in(&self, st: &mut Core, tag: &str) -> Vec<String> {
        st.store
            .live()
            .into_iter()
            .filter(|j| j.place.tag.as_deref() == Some(tag))
            .map(|j| j.id)
            .collect()
    }

    /// Job ID is bumped to priority 1 (the user's `exec/bump`); false when the queue doesn't hold it live (an ended job
    /// is not bumped: `exec/bump` then answers that no queue holds it).
    pub(super) fn bump_in(&self, st: &mut Core, id: &str) -> bool {
        self.set_own_in(st, id, Priority::P1)
    }

    /// What job ID starts from (its `Pending`).
    pub(super) fn pending_in(&self, st: &mut Core, id: &str) -> Option<crate::exec::Pending> {
        st.job(id).and_then(|j| j.pending)
    }

    /// Every job the job store holds, ended or not (LIVE: only those that have not ended, a canary left out), by id.
    pub(super) fn jobs_in(&self, st: &mut Core, live: bool) -> Vec<QJob> {
        if live {
            st.store.live()
        } else {
            st.store.jobs()
        }
    }

    /// Job ID as the job store holds it, ended or not, for the tests: a product reader reads the record off the owner
    /// ([`Queue::job`]).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn job_in(&self, st: &mut Core, id: &str) -> Option<QJob> {
        st.store.record(id)
    }

    /// The jobs of a listing and each live one's row and facts ([`Queue::listed`]): the store's own bodies, none copied.
    pub(super) fn listed_in(&self, st: &mut Core, live_only: bool, now: u64) -> JobList {
        // a canary is no job of the live list, and it is one of the list of all
        let (jobs, ended): (Vec<Arc<jb::Job>>, Vec<jb::EndedFacts>) = if live_only {
            (st.store.live_arcs(), Vec::new())
        } else {
            let mut jobs = st.store.unended_arcs();
            let (here, in_file) = st.store.ended_for_list();
            jobs.extend(here);
            (jobs, in_file)
        };
        let minutes = st.quiet_minutes.as_ref().map_or(QUIET_MINUTES, |r| r());
        let mut rows = HashMap::new();
        for j in jobs.iter().filter(|j| j.phase.ended().is_none()) {
            let row = self.row_in(st, &j.id);
            let live = if j.phase.queued() {
                Default::default()
            } else {
                st.live.row(&j.id, now, minutes)
            };
            rows.insert(j.id.clone(), (row, live));
        }
        JobList { jobs, ended, rows }
    }

    /// Job ID's row as the job store has it, while it is live: where its attempt is (none while it waits), the
    /// attempt's number on a runner, and why it waits, rendered from its phase.
    pub(super) fn row_in(&self, st: &mut Core, id: &str) -> Option<Row> {
        let j = st.job(id)?;
        let site = j.phase.site();
        Some(Row {
            machine: site.as_ref().map(|s| s.name().to_string()),
            attempt: matches!(site, Some(Site::Runner(_))).then_some(j.attempt),
            waiting: match &j.phase {
                Phase::Ready { why, .. } => Some(jb::render::why(why)),
                Phase::Held(_) => Some(Self::wait_words(st, &j)),
                // a server's running is a wait on the user: it ends when they stop it
                Phase::Running { .. } if j.kind == jb::Kind::Server => {
                    Some("the user stops it".into())
                }
                _ => None,
            },
            priority: j.own.number(),
            placed_why: j.placed_why.clone(),
        })
    }

    /// Why TO can't take job Q at all (unknown, or one of the placement filters that waiting doesn't change: trust,
    /// the OS, features, the send and accept modes, the matrix cell), in words; none when it can, now or once it is
    /// ready again.
    pub(super) fn refusal_on(&self, st: &Core, q: &QJob, to: &Machine) -> Option<String> {
        let name = match to {
            Machine::Auto => return Some("name a machine".into()),
            Machine::Local => LOCAL,
            Machine::Runner(n) => n.as_str(),
        };
        if *to != Machine::Local && !st.runners.contains_key(name) {
            return Some(format!("no runner {name} (`drgnx runner list` shows them)"));
        }
        if *to != Machine::Local && q.place.local_only {
            return Some("it runs on this machine only".into());
        }
        let mut moved = q.clone();
        moved.place.machine = to.clone();
        let job = Self::forseti_job(&moved);
        let (cands, off) = self.candidates(st, &job, &moved, None);
        let Some(c) = cands.iter().find(|c| c.name == name) else {
            return Some(
                off.iter()
                    .find(|r| r.machine == name)
                    .map(|r| format!("{}: {}", r.machine, wait_text(&r.reason)))
                    .unwrap_or_else(|| format!("{name} can't take it")),
            );
        };
        let ahead = st
            .frozen(q)
            .as_deref()
            .map_or(0, Frozen::commits_not_on_origin);
        match forseti::place::filter(
            &job,
            c,
            moved.place.send.forseti(self.local_takes_jobs(st)),
            moved.place.machines_cell,
            ahead,
        ) {
            Ok(())
            | Err(
                WaitReason::Benched
                | WaitReason::NeedsLogin
                | WaitReason::NeedsKeys
                | WaitReason::AwaitingConfirm
                | WaitReason::DesktopUnreachable { .. }
                | WaitReason::DrainWaits,
            ) => None,
            Err(r) => Some(format!("{name}: {}", wait_text(&r))),
        }
    }

    /// The user moves job ID to TO: one that waits is pinned there and the tick woken ([`Moved::Requeued`]); one that
    /// runs is left running ([`Moved::Running`], where); one already there is left alone. A machine that can't take it
    /// is refused with why ([`Queue::refusal_on`]).
    pub(super) fn move_job_in(
        &self,
        st: &mut Core,
        id: &str,
        to: Machine,
        by: &str,
    ) -> villa::Result<Moved> {
        let q = st
            .job(id)
            .ok_or_else(|| villa::Error::invalid(format!("no job {id} in the queue")))?;
        let site = (!q.phase.queued()).then(|| q.phase.site()).flatten();
        let here = site.as_ref().map(|s| match s {
            Site::Local => Machine::Local,
            Site::Runner(r) => Machine::Runner(r.clone()),
        });
        if here.as_ref() == Some(&to) || (here.is_none() && q.place.machine == to) {
            return Ok(Moved::Same);
        }
        if let Some(why) = self.refusal_on(st, &q, &to) {
            return Err(villa::Error::refused(why));
        }
        if let Some(s) = site {
            return Ok(Moved::Running(s.name().to_string()));
        }
        let target = match &to {
            Machine::Runner(n) => n.as_str(),
            _ => LOCAL,
        };
        tracing::warn!("runners: job {id} moved to {target} by {by}");
        st.store.edit(id, |j| {
            j.place.machine = to;
            j.place.by_user = true;
            j.place.moved_by = Some(by.to_string());
        })?;
        st.ask_place();
        Ok(Moved::Requeued)
    }

    /// The projects' send modes may have changed: each queued job goes by its project's mode as MODE says it now (none: the
    /// settings do not know the project, and the mode the job came with stands), and the queue places again when one
    /// moved. A wider mode is only for a job that is ready to leave: its inputs are frozen for a runner, and its starter's
    /// `machines` cell was asked. Another one stays here, as it was started. The ids that changed.
    pub(super) fn send_modes_in(
        &self,
        st: &mut Core,
        mode: &dyn Fn(&str) -> Option<SendMode>,
    ) -> Vec<String> {
        let mut changed = vec![];
        for q in st.store.live() {
            if !q.phase.queued() {
                continue;
            }
            let Some(to) = mode(q.spec.project.as_str()) else {
                continue;
            };
            let may_widen = !q.place.cell_unasked && st.frozen(&q).is_some();
            if to == q.place.send || (to.wider_than(q.place.send) && !may_widen) {
                continue;
            }
            match st.store.edit(&q.id, |j| j.place.send = to) {
                Ok(_) => changed.push(q.id),
                Err(e) => tracing::warn!("runners: job {}: {}", q.id, e.message()),
            }
        }
        if !changed.is_empty() {
            st.ask_place();
        }
        changed
    }

    /// `jobs start --force` of queued job ID by BY: the job's soft holds are passed ([`Placement::forced_by`]: placement
    /// skips the head's reservation, a pressure and the battery for it, and the machine's admission passes the
    /// battery). The record names BY and one WARN line says so. A job
    /// the queue doesn't hold, or one that is not queued, is refused, saying so.
    pub(super) fn force_job_in(&self, st: &mut Core, id: &str, by: &str) -> villa::Result<()> {
        let q = st
            .job(id)
            .ok_or_else(|| villa::Error::invalid(format!("no job {id} in the queue")))?;
        if !q.phase.queued() {
            return Err(villa::Error::refused(format!("job {id} is not queued")));
        }
        // a job held for jobs, a path, its inputs or the user waits for a fact, not for a soft hold of a machine
        if matches!(q.phase, Phase::Held(_)) {
            return Err(villa::Error::refused(format!(
                "job {id} is held, not waiting on a machine: {}; --force passes the machines' soft holds only",
                jb::render::phase(&q.phase)
            )));
        }
        tracing::warn!("runners: job {id} started past its soft holds by {by}");
        st.store
            .edit(id, |j| j.place.forced_by = Some(by.to_string()))?;
        st.ask_place();
        Ok(())
    }

    /// Why TO can't take job ID ([`Queue::refusal_on`]); a job the queue doesn't hold, saying so.
    pub(super) fn refusal_in(&self, st: &mut Core, id: &str, to: &Machine) -> Option<String> {
        match st.job(id) {
            Some(q) => self.refusal_on(st, &q, to),
            None => Some(format!("no job {id} in the queue")),
        }
    }

    /// The user's Restart of job ID, which runs on a runner, on TO: its attempt there is cancelled and the job goes
    /// back to the queue pinned to TO (`Effect::Requeue`); what ended comes back as outcomes. A job that runs here is
    /// the job layer's to stop and start again.
    pub(super) fn restart_on_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        to: Machine,
        by: &str,
        now: u64,
    ) -> villa::Result<Vec<Outcome>> {
        let q = st
            .job(id)
            .ok_or_else(|| villa::Error::invalid(format!("no job {id} in the queue")))?;
        if q.phase.runner().is_none() || matches!(q.phase, Phase::Stopping { .. }) {
            return Err(villa::Error::invalid(format!(
                "job {id} doesn't run on a runner"
            )));
        }
        if let Some(why) = self.refusal_on(st, &q, &to) {
            return Err(villa::Error::refused(why));
        }
        // the record notes the restart: who asked, when, the attempt it ends and the machine it ran on
        let note = RestartNote {
            by: by.to_string(),
            at: now,
            attempt: st.attempts.current(id).map_or(0, |(n, _)| n),
            from: q.phase.runner().unwrap_or(LOCAL).to_string(),
        };
        tracing::warn!(
            "runners: job {id} restarted on {} by {by} (attempt {} on {} ended)",
            match &to {
                Machine::Runner(n) => n.as_str(),
                _ => LOCAL,
            },
            note.attempt,
            note.from
        );
        st.store.edit(id, |j| {
            j.place.machine = to;
            j.place.by_user = true;
            j.place.restarts.push(note);
        })?;
        let effects = st.attempts.step(
            now,
            AEvent::Move {
                job: id.into(),
                reason: attempts::MOVED,
            },
        );
        let mut out = vec![];
        self.apply(b, st, effects, now, &mut out);
        st.ask_place();
        Ok(out)
    }

    /// The user moves session SESSION: its next jobs go to TO (those started without a machine of their own), kept in
    /// `runtime.db` with the session's row. A machine the queue doesn't know is refused.
    /// The machine's word (`local` or a runner's name), which [`Queue::prefer`] gives the keeper once the owner has
    /// answered: the callback is the caller's, never run on the owner thread.
    pub(super) fn prefer_in(
        &self,
        st: &mut Core,
        session: &str,
        to: Machine,
    ) -> villa::Result<String> {
        if let Machine::Runner(n) = &to
            && !st.runners.contains_key(n)
        {
            return Err(villa::Error::invalid(format!(
                "no runner {n} (`drgnx runner list` shows them)"
            )));
        }
        let word = match &to {
            Machine::Auto => return Err(villa::Error::invalid("name a machine")),
            Machine::Local => LOCAL.to_owned(),
            Machine::Runner(n) => n.clone(),
        };
        st.prefs.insert(session.to_owned(), to);
        Ok(word)
    }

    pub(super) fn forseti_job(j: &QJob) -> Job {
        let mut spec = j.spec.clone();
        spec.local_only |= j.place.local_only || j.place.machine == Machine::Local;
        if let Machine::Runner(n) = &j.place.machine {
            spec.on = Some(n.clone());
        }
        if j.place.heavy {
            spec.weight = Weight::Heavy;
        }
        spec.keys = j.place.keys.clone();
        spec.writes = j.place.writes.clone();
        // a job that declares what it writes or makes runs in a private copy, whose changes and outputs come back
        spec.writes_tree = !spec.writes.is_empty() || !spec.outputs.is_empty();
        Job {
            id: JobId(j.id.clone()),
            spec,
            own: j.own,
            submitted: j.submitted,
            state: JobState::Queued,
            attempt: j.attempt,
            evicted_once: false,
            disturbed: false,
            blocked_caller: false,
        }
    }
}
