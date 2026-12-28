use super::*;

/// What a job refused for REASON needs of the machine's room, MiB: its free memory, or its ceiling for jobs. None: the
/// refusal is not for room.
pub(super) fn room_need(reason: &WaitReason) -> Option<u64> {
    match reason {
        WaitReason::NoRoom { need_mib, .. } | WaitReason::OverCeiling { need_mib, .. } => {
            Some(*need_mib)
        }
        _ => None,
    }
}

impl Queue {
    /// The machine queued job ID waits for: the machine of its room refusal (it waits for room there), else of its
    /// first refusal, else this machine.
    pub(super) fn waits_on(st: &Core, id: &str) -> String {
        let refusals = match st.job(id).map(|q| q.phase.clone()) {
            Some(Phase::Ready {
                why: Why::Machines(v),
                ..
            }) => v,
            _ => vec![],
        };
        refusals
            .iter()
            .find(|r| room_need(&r.reason).is_some())
            .or(refusals.first())
            .map_or_else(|| LOCAL.to_string(), |r| r.machine.clone())
    }

    /// The room the head of the queue needs: the need of its own room refusal (the one room formula's answer on the
    /// machine it waits for), none when no machine refused it for room.
    pub(super) fn head_need(st: &Core, id: &str) -> Option<u64> {
        match st.job(id).map(|q| q.phase.clone()) {
            Some(Phase::Ready {
                why: Why::Machines(v),
                ..
            }) => v.iter().find_map(|r| room_need(&r.reason)),
            _ => None,
        }
    }

    /// Each queued job's expected time on the machine it waits for ([`Queue::waits_on`]): the one input of the queue's
    /// shortest-first order, read by the tick and by the queue's view alike.
    pub(super) fn order_expected(st: &Core, queued: &[Job]) -> HashMap<JobId, Expected> {
        queued
            .iter()
            .map(|j| {
                let on = Self::waits_on(st, &j.id.0);
                (j.id.clone(), st.expected_on(&j.spec, &on))
            })
            .collect()
    }

    /// The test seam that counts this queue's ticks and holds one.
    #[cfg(any(test, feature = "test-support"))]
    pub fn tick_gate(&self) -> watch::TickGate {
        self.watch.gate.clone()
    }

    /// What the jobs that run here use now, from their slices: the owner reads it on the interval of the sample, only
    /// while a job runs here ([`super::wake::Clock::sampling`]). Admission's budget and eviction read the use.
    pub(super) fn sample_in(&self, b: &saman::Blocking, st: &mut Core, _now: u64) -> Ticked {
        let t = Ticked::default();
        let key = st.wake_key();
        self.count_local_use(b, st);
        let live = st.store.live_arcs();
        // the memory the jobs use now may let a waiting job in
        let waits = live.iter().any(|j| j.phase.queued());
        if waits || !t.evict.is_empty() || !t.outcomes.is_empty() || st.wake_key() != key {
            st.wake = st.wake.or(super::wake::Wake::BOTH);
        }
        t
    }

    /// The pass of [`Msg::Tick`] and [`Msg::Due`] over ST: graces that ended, the wall maximum, the health checks, the
    /// store's deadlines; and, when PLACE (a message asked for it, or the clock work changed what placement reads), every
    /// queued job in the queue's order, placed or told why it waits.
    pub(super) fn tick_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        now: u64,
        mut place: bool,
    ) -> Ticked {
        #[cfg(any(test, feature = "test-support"))]
        self.watch.gate.enter();
        let mut t = Ticked::default();
        let key = st.wake_key();
        for (job, attempt) in st.attempts.graces_due(now) {
            let effects = st.attempts.step(
                now,
                AEvent::GraceEnded {
                    job: job.clone(),
                    attempt,
                },
            );
            self.apply(b, st, effects, now, &mut t.outcomes);
            Self::put_attempts(st, &job);
        }
        // a running attempt silent past its wall maximum is asked once, then ended: the hub's own bound
        let effects = st.attempts.step(now, AEvent::Tick);
        let mut jobs: std::collections::BTreeSet<String> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::ResumeLog { job, .. }
                | Effect::Requeue { job, .. }
                | Effect::Lost { job }
                | Effect::Verdict { job, .. } => Some(job.clone()),
                _ => None,
            })
            .collect();
        // a runner that did not say in time that a stopped attempt ended may get its job again: placement reads that
        let over = st.attempts.stops_over(now);
        place |= !over.is_empty();
        jobs.extend(over);
        // an attempt that the hub ended by its own bound, or whose end its runner never said, reads no slot any more. One
        // that is open (it is asked for its word) reads its slot still, whatever became of the job's other attempts
        for job in &jobs {
            let on: std::collections::BTreeSet<String> = st
                .attempts
                .of(job)
                .into_iter()
                .filter(|(_, a)| !a.state.open())
                .map(|(_, a)| a.runner)
                .collect();
            for name in on {
                Self::slot_may_end(st, &name, job);
            }
        }
        self.apply(b, st, effects, now, &mut t.outcomes);
        for job in jobs {
            Self::put_attempts(st, &job);
        }
        // what ended outside a tick (a release, a stop, a need's cascade at entry) is told now
        t.outcomes.append(&mut st.outbox);
        // the store's retention (the old ended jobs and every table that grows beside them), once a day over the hub's
        // starts, by the bounds the settings say now
        if now >= jb::retention::next_run(st.store_pruned, now) {
            st.store_pruned = now;
            let bounds = st.retention.as_ref().map_or_else(Default::default, |r| r());
            // the file keeps the time of a whole run only
            let ran_at = match st.store.retain(bounds, now) {
                Ok(_) => Some(now),
                Err(e) => {
                    tracing::warn!("runners: the job store's retention: {}", e.message());
                    None
                }
            };
            let prune = super::graph::Prune::new(now, bounds.graph_event_days);
            self.graph_prune_in(st, prune, ran_at);
        }
        let names: Vec<String> = st.runners.keys().cloned().collect();
        for name in names {
            self.health(b, st, &name, now);
        }
        // the logs that were not read in time: their jobs go back with no rows
        self.give_up_reads(b, st, now, &mut t.outcomes);
        // the clock: deadlines of waits, time boxes of frozen jobs, the stop waits: only the jobs whose time has come are
        // looked at ([`jb::Store::run_due`]). A grace is not among them: the attempt protocol ended it above
        let ctx = st.ctx_local(now);
        match st.store.run_due(&ctx) {
            Ok(fx) => self.carry(b, st, fx, None, now, &mut t.outcomes),
            Err(e) => tracing::warn!("runners: the job store's clock: {}", e.message()),
        }
        // the hub's own producers (§2.1's sources), every ten minutes (a pass comes at each event, so the first one that
        // is due after the ten minutes runs it), on the hub folder's file system. This machine's disk has one guard, its
        // `serve`'s (its `disk` frames, as on every runner: audit D10); the hub keeps no register of its own. The pass
        // lists, plans and removes on the queue's disk thread, never on the owner (audit M1) and never on the file thread
        // (a slow disk there held the queue's output and the job layer's starts: the c46 gate), and its result comes
        // back as a message
        if now >= st.local_disk_next {
            st.local_disk_next = now + LOCAL_DISK_EVERY_S;
            // what runs is the job store's to say: a live job's folder is an active pin of the pass
            let active: std::collections::BTreeSet<String> = st
                .store
                .live_arcs()
                .into_iter()
                .map(|j| j.id.clone())
                .collect();
            let (pass, root) = (st.disk.sources_pass(), self.exec_root.clone());
            Self::disk_effect(
                st,
                "the hub's disk sources",
                move |b| pass.run(b, &root, &active, now),
                Some(Box::new(|_, _, st: &mut Core, ran| {
                    if let Some(ran) = ran {
                        st.disk.sources_done(ran);
                    }
                    vec![]
                })),
            );
        }
        // the clock work above may have changed what placement reads (a grace that ended, a deadline, a health check
        // that made a canary): then it places in this pass, else only what a message asked for does
        place |= !t.outcomes.is_empty() || st.wake_key() != key;
        if !place {
            return t;
        }
        // what the jobs here use now, from their slices
        self.count_local_use(b, st);
        // a result on a machine that can never take its job: the build runs again before anything is placed
        self.wrong_machines(b, st, now, &mut t.outcomes);
        // the jobs held for their inputs: each whose inputs are all there is placed below, in this tick
        self.review_held(b, st, now, &mut t.outcomes);
        // a job's needs before anything else (design §5.2 item 2): the store holds a job whose need hasn't ended, and
        // ends one whose need failed; a path held exclusively (a `locked` cache, `state`): one job at a time; of two
        // queued jobs naming one, the first by id goes on and the other waits for it, as it waits for a running holder
        let mut queued: Vec<Job> = vec![];
        let mut held: BTreeMap<PathBuf, JobId> = BTreeMap::new();
        for j in st.store.live_arcs() {
            let ahead = match &j.phase {
                Phase::Ready { .. } | Phase::Held(Held::StatePath { .. }) => {
                    let mine = Core::held_paths(&j.spec);
                    st.state_holder(&j.id, &j.spec).or_else(|| {
                        mine.iter()
                            .find_map(|p| held.get(p).map(|h| (p.clone(), h.clone())))
                    })
                }
                _ => continue,
            };
            let ev = match (&j.phase, ahead) {
                (_, Some((path, holder))) => Some(jb::Event::Holds {
                    path,
                    holder: holder.0,
                }),
                (Phase::Held(_), None) => Some(jb::Event::HolderGone),
                (_, None) => None,
            };
            if let Some(ev) = ev {
                let fx = st.apply(&j.id, ev, now);
                self.carry(b, st, fx, None, now, &mut t.outcomes);
            }
            if let Some(j) = st
                .job(&j.id)
                .filter(|j| matches!(j.phase, Phase::Ready { .. }))
            {
                for p in Core::held_paths(&j.spec) {
                    held.insert(p, JobId(j.id.clone()));
                }
                queued.push(Self::forseti_job(&j));
            }
        }
        // a consumer lifts what it needs, queued or running: eviction reads a running job's priority (each look at
        // the jobs here lifts it, [`Core::local_running`])
        let all: Vec<Job> = st
            .store
            .live_arcs()
            .iter()
            .map(|j| Self::forseti_job(j))
            .collect();
        let eff = Self::effective_in(st, &all);
        st.disk_limit.ranks = all
            .iter()
            .map(|j| (j.id.clone(), forseti::ordered_priority(j, &eff, now)))
            .collect();
        Self::tell_priorities(st, &eff);
        Self::drains(st, &eff, now);
        t.evict = self.drain_evict(b, st, &eff, now, &mut t.outcomes);
        if queued.is_empty() {
            // jobs that all wait for others still ask for their artifacts now
            self.look_ahead(b, st, now);
            self.tell_runners(st, &[], now);
            Self::note_disk_waits(st, now);
            return t;
        }
        // the writer is behind (M12): no new start is decided until it catches up; each queued job waits with the reason,
        // written once per episode (a write each tick would put the writer further behind)
        let behind = st.store.behind();
        // the writer's ack that catches it up is the event that places these again ([`Msg::Acked`])
        st.behind_hold = behind.holds_starts(st.behind_hold, &st.settings_of(LOCAL, None).store);
        if st.behind_hold {
            for job in &queued {
                self.store_behind(b, st, &job.id.0, behind, now, &mut t.outcomes);
            }
            self.tell_runners(st, &[], now);
            return t;
        }
        // the order reads each job's history on the machine it waits for (the queue's view reads the same)
        let expected = Self::order_expected(st, &queued);
        let exp = |id: &JobId| expected[id];
        let order = forseti::queue_order(&queued, &eff, &exp, now);
        let project: HashMap<JobId, ProjectId> = queued
            .iter()
            .map(|j| (j.id.clone(), j.spec.project.clone()))
            .collect();
        let weights: HashMap<ProjectId, f64> = st
            .store
            .live_arcs()
            .into_iter()
            .map(|j| (j.spec.project.clone(), j.place.weight))
            .collect();
        let order = st.drr.order(
            &order,
            &eff,
            &|j| forseti::FairOwner::of(project.get(j).cloned().unwrap_or_default()),
            &HashMap::new(),
            &weights,
        );
        let by_id: HashMap<&JobId, &Job> = queued.iter().map(|j| (&j.id, j)).collect();
        for id in &order {
            let job = by_id[id];
            let e = eff.get(id).copied().unwrap_or(job.own);
            self.place(b, st, job, (e, &eff), now, &mut t);
        }
        // the builds a held consumer's inputs started in this tick are placed in it too (each is pinned to its machine)
        let late: Vec<Job> = st
            .store
            .live_arcs()
            .iter()
            .filter(|j| {
                j.kind == jb::Kind::Build
                    && matches!(j.phase, Phase::Ready { .. })
                    && !by_id.contains_key(&JobId(j.id.clone()))
            })
            .map(|j| Self::forseti_job(j))
            .collect();
        for job in &late {
            self.place(b, st, job, (job.own, &eff), now, &mut t);
        }
        // the machines are known now: every waiting job asks for its artifacts, and each build for its own
        self.look_ahead(b, st, now);
        // the jobs no pull gave a job to: still queued after the placing
        let waiting: Vec<(Job, Priority)> = order
            .iter()
            .filter(|id| {
                st.job(&id.0)
                    .is_some_and(|j| matches!(j.phase, Phase::Ready { .. }))
            })
            .map(|id| {
                let job = by_id[id];
                (job.clone(), eff.get(id).copied().unwrap_or(job.own))
            })
            .collect();
        self.tell_runners(st, &waiting, now);
        Self::note_disk_waits(st, now);
        t
    }

    /// Tells each runner the priority that its jobs count with now, by EFF (the effective priorities): a job that a more
    /// important one waits for counts as that one, for the runner's rank and for the job's CPU and disk weights. Only a
    /// change is sent.
    fn tell_priorities(st: &mut Core, eff: &HashMap<JobId, Priority>) {
        let mut open: HashMap<String, BTreeSet<String>> = HashMap::new();
        for j in st.store.live_arcs() {
            let Some((attempt, a)) = st.attempts.current(&j.id) else {
                continue;
            };
            if !a.state.open() || is_canary(&j.id) {
                continue;
            }
            let (runner, nonce) = (a.runner.clone(), a.nonce);
            let priority = eff.get(&JobId(j.id.clone())).copied().unwrap_or(j.own);
            if let Some(rr) = st.runners.get_mut(&runner)
                && rr.prio_told.get(&j.id) != Some(&(attempt, priority))
            {
                rr.session.send(Frame::Priority {
                    r: JobRef {
                        job: j.id.clone(),
                        attempt,
                        nonce,
                    },
                    priority,
                });
                rr.prio_told.insert(j.id.clone(), (attempt, priority));
            }
            open.entry(runner).or_default().insert(j.id.clone());
        }
        for (name, rr) in &mut st.runners {
            let here = open.get(name);
            rr.prio_told
                .retain(|job, _| here.is_some_and(|h| h.contains(job)));
        }
    }

    /// This tick's drains (design §5.6, `forseti::drain`): a whole-machine timing run waits while any P1–P2 job is
    /// queued or running (EFF: the effective priorities); otherwise its named machine drains for it until it ends. A P1
    /// arrival before it starts holds the drain back again, and admission there reopens. A drain whose machine hasn't
    /// emptied in its bound (`forseti::drain_abandon`) gives up: admission there reopens, and the drain starts again
    /// a bound later.
    fn drains(st: &mut Core, eff: &HashMap<JobId, Priority>, now: u64) {
        let prio = |j: &QJob| eff.get(&JobId(j.id.clone())).copied().unwrap_or(j.own);
        let whole = |j: &QJob| j.spec.lane == forseti::Lane::Timing { pinned: None };
        let live = st.store.live_arcs();
        // a job the user paused waits for the user, not for room: its priority holds nothing back
        st.drain_behind = live
            .iter()
            .filter(|j| !whole(j) && !matches!(j.phase, Phase::Held(Held::Paused { .. })))
            .map(|j| prio(j))
            .chain(st.local_running(eff).iter().map(|r| r.priority))
            .filter(|p| *p >= Priority::P2)
            .max();
        let may_start = forseti::drain_may_start(st.drain_behind.is_some());
        let wanted: Vec<(String, String, bool)> = live
            .iter()
            .filter(|j| whole(j) && (may_start || !j.phase.queued()))
            .filter_map(|j| {
                let on = match &j.place.machine {
                    Machine::Local => LOCAL.to_string(),
                    Machine::Runner(n) => n.clone(),
                    Machine::Auto => return None,
                };
                Some((on, j.id.clone(), j.phase.queued()))
            })
            .collect();
        let (mut drains, mut gave_up, mut since) =
            (BTreeMap::new(), BTreeSet::new(), BTreeMap::new());
        for (on, id, queued) in wanted {
            // a run that started has its machine: nothing to give up
            if !queued {
                drains.insert(on, id);
                continue;
            }
            if st.drain_off.get(&on).is_some_and(|&until| until > now) {
                gave_up.insert(id);
                continue;
            }
            let began = st.drain_since.get(&on).copied().unwrap_or(now);
            if forseti::drain_abandon(began, now) {
                st.drain_off
                    .insert(on, now + forseti::drain::DRAIN_ABANDON_S);
                gave_up.insert(id);
                continue;
            }
            since.insert(on.clone(), began);
            drains.insert(on, id);
        }
        st.drain_off.retain(|_, until| *until > now);
        st.drains = drains;
        st.drain_gave_up = gave_up;
        st.drain_since = since;
        if st.drain_since.is_empty() {
            st.drain_evicted.clear();
        }
    }

    /// A drain past its eviction time (`forseti::drain_may_evict_p5`) evicts the running P5 restartable work on its
    /// machine, once each: a job here is returned for the job layer to stop and start again; one on a runner has its
    /// attempt cancelled there and goes back to the queue ([`attempts::EVICTED`]), what ended into OUT.
    fn drain_evict(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        eff: &HashMap<JobId, Priority>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) -> Vec<String> {
        let due: Vec<(String, String)> = st
            .drain_since
            .iter()
            .filter(|(_, began)| forseti::drain_may_evict_p5(**began, now))
            .map(|(on, _)| (on.clone(), st.drains[on].clone()))
            .collect();
        let upkeep = |st: &Core, id: &str| {
            !st.drain_evicted.contains(id)
                && st.job(id).is_some_and(|j| {
                    j.spec.restartable
                        && eff.get(&JobId(id.to_owned())).copied().unwrap_or(j.own) == Priority::P5
                })
        };
        let mut here = vec![];
        for (on, whole) in due {
            let victims: Vec<String> = if on == LOCAL {
                st.local_running(eff)
                    .into_iter()
                    .map(|r| r.id.0)
                    .filter(|k| *k != whole && upkeep(st, k))
                    .collect()
            } else {
                st.on_runner_figures(&on)
                    .into_iter()
                    .filter(|(k, _)| **k != whole && upkeep(st, k))
                    .map(|(k, _)| k.clone())
                    .collect()
            };
            for id in victims {
                st.drain_evicted.insert(id.clone());
                if on == LOCAL {
                    here.push(id);
                    continue;
                }
                let effects = st.attempts.step(
                    now,
                    AEvent::Move {
                        job: id.clone(),
                        reason: attempts::EVICTED,
                    },
                );
                self.apply(b, st, effects, now, out);
                Self::put_attempts(st, &id);
            }
        }
        here
    }

    /// What each runner hears of the queue after this tick's placing (design 5.3.7). WAITING: the queued jobs that no pull
    /// gave a job to this tick, in the queue's order. ORDER: the same order, for the head.
    ///
    /// - `job-waiting`: a runner hears `yes` when a waiting job passes the placement filter for it (it could take the job
    ///   if it pulled), `no` when none does; sent when that changes, and after each `hello-ok` (`waiting_told` is reset by
    ///   the link). It names the free disk that the first job held for the runner's disk needs: the runner has no offer of
    ///   that job, so without it nothing there would look at the disk again.
    /// - the head: the first waiting job of the highest effective priority. When it has waited `head-wait` with no job
    ///   given to it, the hub chooses ONE runner that can take it, the one where it finishes earliest
    ///   (`forseti::finish_with`), and only that runner hears `no-job` with `drain_here`; every other runner keeps its
    ///   pulls. A head that is placed, or gone, ends it, and the chosen runner hears `no-job` without a head.
    fn tell_runners(&self, st: &mut Core, waiting: &[(Job, Priority)], now: u64) {
        // the head: the first of the highest priority
        let head = waiting
            .iter()
            .map(|(_, e)| *e)
            .max()
            .and_then(|top| waiting.iter().find(|(_, e)| *e == top))
            .map(|(j, _)| j);
        match (head, &st.head_since) {
            (Some(h), Some((was, _))) if *was == h.id => {}
            (Some(h), _) => st.head_since = Some((h.id.clone(), now)),
            (None, _) => st.head_since = None,
        }
        // a chosen runner that no longer drains for the head ends
        if let Some((_, id)) = &st.drain_head
            && st.head_since.as_ref().is_none_or(|(h, _)| h != id)
        {
            st.drain_head = None;
        }
        let mut can: BTreeSet<String> = BTreeSet::new();
        // each runner's room head: the first waiting job of the highest priority that it could take, with its need there
        let mut room: BTreeMap<String, forseti::control::RoomHead> = BTreeMap::new();
        // the free disk at which the first of the jobs that a runner's disk holds starts there
        let mut disk: BTreeMap<String, u64> = BTreeMap::new();
        let mut finish: Vec<(String, f64)> = vec![];
        for (job, prio) in waiting {
            let Some(q) = st.job(&job.id.0) else { continue };
            let (cands, off) = self.candidates(st, job, &q, None);
            let (need, low) = (q.disk_need_mib(), forseti::disk::hold::low(&job.spec));
            let send = q.place.send.forseti(self.local_takes_jobs(st));
            let ahead = st
                .frozen(&q)
                .as_deref()
                .map_or(0, Frozen::commits_not_on_origin);
            for c in cands.iter().filter(|c| st.runners.contains_key(&c.name)) {
                let never = off
                    .iter()
                    .any(|f| f.machine == c.name && matches!(f.class, Class::Never));
                if never
                    || forseti::place::filter(job, c, send, q.place.machines_cell, ahead).is_err()
                {
                    continue;
                }
                // its last attempt there has not ended: nothing that ends there now lets the job in
                if st.attempts.stopping_on(&job.id.0, &c.name).is_some() {
                    continue;
                }
                // the disk limit holds it: a drain or free room there would not start it
                let ready = st.runners.get(&c.name).and_then(|r| r.ready.as_ref());
                if q.place.forced_by.is_none()
                    && ready.is_some_and(|rd| st.disk_limit_wait(job, &c.name, rd).is_some())
                {
                    continue;
                }
                can.insert(c.name.clone());
                let ready = st.runners.get(&c.name).and_then(|r| r.ready.as_ref());
                if let Some(d) = ready.and_then(|r| r.disk)
                    && d.hold(need, low).is_some()
                {
                    let at = need + forseti::disk::hold::floor_of(d.stop_mib, low);
                    let least = disk.entry(c.name.clone()).or_insert(at);
                    *least = at.min(*least);
                }
                if room.get(&c.name).is_none_or(|h| *prio > h.prio) {
                    let est = st.estimate_on(
                        &job.spec,
                        q.place.sizing.as_ref(),
                        &c.name,
                        0,
                        !q.oom_grants.is_empty(),
                    );
                    let need = est.counted_mib(st.pause_swap_of(&c.name)).unwrap_or(0);
                    room.insert(
                        c.name.clone(),
                        forseti::control::RoomHead {
                            prio: *prio,
                            need_mib: need.max(job.spec.mem_mib.min),
                        },
                    );
                }
                if head.is_some_and(|h| h.id == job.id) {
                    let e = forseti::finish_with(job, c, now, &st.learned, None).expected_s;
                    finish.push((c.name.clone(), e));
                }
            }
        }
        // one runner drains for the head after head-wait
        if st.drain_head.is_none()
            && let Some((id, since)) = &st.head_since
            && now >= since + super::wake::head_wait_s(&st.settings_of(LOCAL, None))
            && let Some((name, _)) = finish
                .iter()
                .min_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
        {
            st.drain_head = Some((name.clone(), id.clone()));
        }
        let drain = st.drain_head.clone();
        let names: Vec<String> = st.runners.keys().cloned().collect();
        for name in names {
            let yes = can.contains(&name);
            let told = match (&drain, head) {
                (Some((on, id)), Some(h)) if *on == name && h.id.0 == id.0 => {
                    Some(forseti::control::Head {
                        job: id.clone(),
                        est: st.estimate_on(
                            &h.spec,
                            st.job(&h.id.0)
                                .and_then(|q| q.place.sizing.clone())
                                .as_ref(),
                            &name,
                            0,
                            st.job(&h.id.0).is_some_and(|q| !q.oom_grants.is_empty()),
                        ),
                        drain_here: true,
                    })
                }
                _ => None,
            };
            let Some(rr) = st.runners.get_mut(&name) else {
                continue;
            };
            let told_room = (yes, room.get(&name).copied(), disk.get(&name).copied());
            if rr.waiting_told != Some(told_room) {
                rr.session.send(Frame::JobWaiting {
                    yes,
                    head: told_room.1,
                    disk_mib: told_room.2,
                });
                rr.waiting_told = Some(told_room);
            }
            if rr.head_told != told {
                rr.session.send(Frame::NoJob { head: told.clone() });
                rr.head_told = told;
            }
        }
    }

    /// Why a runner whose last state is RD (none until it has told one) may not be given job JOB (none: a build that
    /// is no queued job) that needs DISK_NEED_MIB of disk, if it may not: its controller holds it (its reason; a drain
    /// for JOB itself holds nothing, nor for a job with estimate EST that may backfill, nor the disk's pressure a light
    /// one, nor a paused job one of a higher effective priority: [`forseti::control::holds_for`]), or its disk does not
    /// cover the job. A hint from the last state; the pull is what gives a job ([`Self::pull_refusal`]).
    pub(super) fn hint_refusal(
        rd: Option<&ReadyNow>,
        job: Option<(&Job, Priority, &forseti::estimate::KeyEstimate)>,
        disk_need_mib: u64,
    ) -> Option<WaitReason> {
        let rd = rd?;
        let held = match job {
            Some((j, eff, est)) => {
                forseti::control::holds_for(&rd.state, &j.id, eff, est, j.spec.heavy())
            }
            None => rd.state.state.holds(&JobId(String::new())),
        };
        if let Some(reason) = held {
            return Some(reason.wait_reason(rd.state.mode));
        }
        let low = job.is_some_and(|(j, ..)| forseti::disk::hold::low(&j.spec));
        if let Some(why) = rd.disk.and_then(|d| d.hold(disk_need_mib, low)) {
            return Some(why);
        }
        None
    }

    /// Why runner NAME (R) has no pull that JOB (QJOB in the store) of effective priority EFF fits, if it has none: it
    /// said no state yet, its controller is not in `fill`, its disk does not cover the job, it has no standing pull, or
    /// its pull's free figure does not cover the job's need by the start rule ([`forseti::control::fits`]).
    fn pull_refusal(
        st: &Core,
        (name, r): (&str, &Remote),
        (job, eff): (&Job, Priority),
        q: &QJob,
    ) -> Option<WaitReason> {
        let min = job.spec.mem_mib.min;
        let Some(rd) = r.ready.as_ref() else {
            return Some(WaitReason::NoRoom {
                need_mib: min,
                free_mib: 0,
            });
        };
        let disk_mib = q.disk_need_mib();
        let est = st.estimate_on(
            &job.spec,
            q.place.sizing.as_ref(),
            name,
            q.evictions,
            !q.oom_grants.is_empty(),
        );
        if let Some(why) = Self::hint_refusal(Some(rd), Some((job, eff, &est)), disk_mib) {
            return Some(why);
        }
        let free = r.pull.unwrap_or(rd.state.free_for_jobs_mib);
        // a job that the runner admitted after its last state is on the machine, and that state does not count it
        let state = if st.on_runner(name) > 0 {
            rd.state.beside_a_job()
        } else {
            rd.state.clone()
        };
        let fit = forseti::control::fits(&est, min, &state, free);
        // a job started past its soft holds is held by no limit of the disk
        let forced = q.place.forced_by.is_some();
        let limit = (r.pull.is_some() && !forced)
            .then(|| st.disk_limit_wait(job, name, rd))
            .flatten();
        match (fit, r.pull) {
            // a job that the limit holds says so also while it lacks room: its memory is kept while it waits so
            (Err(why), Some(_)) if limit.is_some() && room_need(&why).is_some() => limit,
            (Err(why), _) => Some(why),
            // it fits, but the runner has not asked: it waits for the pull, never for memory (`jobs why` said "needs 512
            // MiB; 18969 MiB is free")
            (Ok(()), None) => Some(WaitReason::NoPull),
            (Ok(()), Some(_)) if forced => None,
            (Ok(()), Some(_)) => {
                limit.or_else(|| st.disk_memory_kept(job, &est, (&state, free), name, rd))
            }
        }
    }

    /// Whether in-place JOB (QJOB in the store; EFFS the effective priorities) may start on this machine now: by
    /// count when the machine admits by count, else on this machine's serve: its last `state` (none yet: it waits
    /// for one), its disk, and the one room formula on that frame with its standing pull
    /// ([`crate::runners::local::in_place`]; the manager's call, 2026-12-20: one admission path). Its grant, or why
    /// it waits.
    fn in_place_admit(
        &self,
        st: &Core,
        job: &Job,
        q: &QJob,
        effs: &HashMap<JobId, Priority>,
    ) -> Result<Grant, WaitReason> {
        let spec = &job.spec;
        if let Admission::Fixed(n) = self.local.admission() {
            let running = st.local_running(effs).len();
            return crate::runners::local::by_count(spec, running, n);
        }
        let r = st.runners.get(LOCAL);
        let Some(rd) = r.and_then(|r| r.ready.as_ref()) else {
            return Err(WaitReason::NoRoom {
                need_mib: spec.mem_mib.min,
                free_mib: 0,
            });
        };
        let disk_mib = q.disk_need_mib();
        let low = forseti::disk::hold::low(spec);
        if let Some(why) = rd.disk.and_then(|d| d.hold(disk_mib, low)) {
            return Err(why);
        }
        let est = st.estimate_on(
            spec,
            q.place.sizing.as_ref(),
            LOCAL,
            q.evictions,
            !q.oom_grants.is_empty(),
        );
        let pulling = r.is_some_and(|r| r.pull.is_some());
        // the machine's cores from its last probe (none yet: the job's own range stands)
        let cores = r
            .and_then(|r| r.probe_facts.as_ref())
            .map_or(u32::MAX, |p| p.cores);
        let eff = effs.get(&job.id).copied().unwrap_or(job.own);
        // the jobs that act in place are in no state of this machine's serve
        let state = if st.on_runner(LOCAL) > 0 || !st.local_running(effs).is_empty() {
            rd.state.beside_a_job()
        } else {
            rd.state.clone()
        };
        crate::runners::local::in_place((&job.id, eff), spec, &est, &state, pulling, cores)
    }

    /// The machines that might take JOB (QJOB in the store): this machine (a keyed job's keys reach it through the
    /// hub's key socket, `exec::keys`), then every runner, but a `shared` one its overlay may not reach; each waits the
    /// time its inputs take to be made present there, and one where an input can't be is kept off
    /// ([`Self::cost_inputs`]). The second value is every machine kept off before placement, each with its refusal. Each runner's transfer counts its overlay's bytes unless an attempt there synced these inputs
    /// before. The hub does not judge memory here: the runner is the one admitter, and a refusal it made is held by
    /// its room: a runner whose last `room` does not cover the job's minimum is not offered it. AT is the time and the
    /// job's effective priority (a call with none, the head's reservation, ignores the room).
    pub(super) fn candidates(
        &self,
        st: &Core,
        job: &Job,
        q: &QJob,
        at: Option<(u64, Priority)>,
    ) -> (Vec<Candidate>, Vec<Refusal>) {
        let eff = at.map(|(_, eff)| eff);
        let at = at.map(|(now, _)| now);
        // the job's runs on every machine: each candidate's estimate reads them, with what placement learned
        let history = st.history_of(&forseti::history_key(&job.spec));
        // the kind pin: a job that acts in place (a session's, a sealed, a keyed, a progress-watched one, a server) is
        // offered this machine's in-place path and no runner; a runner job (a stage of a check, an artifact build) is
        // offered runners only, this machine's own in-process runner among them; every other job (a plain user
        // command) is offered this machine's in-place path and the other runners
        let pinned = job.spec.local_only;
        let runner_job = Self::is_runner_job(job, q);
        let mut cands = vec![];
        if pinned || !runner_job {
            cands.push(Candidate {
                name: LOCAL.into(),
                local: true,
                trust: RunnerTrust::Mine,
                keys_allowed: vec![],
                os: Os::Linux,
                features: job.spec.features.clone(),
                state: RunnerState::Ready,
                accept: Accept::All,
                link_bps: None,
                // the inputs' copies are costed apart ([`Self::cost_inputs`])
                missing_bytes: 0,
                start_s: 0.0,
                wait_s: 0.0,
                speed: 1.0,
                history: history.clone(),
                counts: st.settings_of(LOCAL, None).history,
                cloud: None,
            });
        }
        let mut off = vec![];
        // an artifact build this machine can't make, or an artifact on a runner, keeps the job off this machine
        // the stage's architecture is the plan's choice: a machine of another one never takes the job
        // a stage no machine's architecture fits waits, naming it: a runner of that architecture may be added
        let arch_wait =
            |m: &str, why: String| refusal(m, WaitReason::Trust(why), Class::Transient, None);
        let want = q.place.arch.as_deref();
        let wrong_arch = |machine: &str, have: &str| {
            want.filter(|w| *w != have)
                .map(|w| format!("it is for {w}; {machine} is {have}"))
        };
        // a job started past its soft holds (`jobs start --force`) is held off a machine by none of them
        let forced = q.place.forced_by.is_some();
        let mut local_off = false;
        if let Some(why) = wrong_arch("this machine", LOCAL_ARCH) {
            cands.clear();
            local_off = true;
            off.push(arch_wait(LOCAL, why));
        } else if let Some((why, class)) = self.local_refusal(st, job, forced) {
            cands.clear();
            local_off = true;
            off.push(refusal(LOCAL, why, class, None));
        }
        let leave = if q.place.unregistered.is_some() {
            // a tree in no registered project has no project to key a runner's state, opt-ins or allow-lists on: here
            // only
            Some(WaitReason::NotRegistered(
                q.place.unregistered.clone().unwrap_or_default(),
            ))
        } else if let Some(why) = not_allowed(&st.allow, job, &q.place) {
            // a digest its project has not allowed is pulled nowhere, here included: it waits and says what allows it
            cands.clear();
            Some(why)
        } else {
            None
        };
        // a job in no registered project stays on this machine: its in-place path takes it (a runner job: its own
        // runner), so this machine is never among the machines kept off for it
        let only_local = leave.is_some() && q.place.unregistered.is_some() && !local_off;
        if let Some(why) = leave {
            for name in st.runners.keys() {
                if !(only_local && name == LOCAL) {
                    off.push(refusal(name, why.clone(), Class::Never, None));
                }
            }
            if !only_local {
                return (cands, off);
            }
        }
        let inputs = st.frozen(q);
        let users = self.where_its_jobs_run(st, q);
        for (name, r) in &st.runners {
            // this machine's own runner is the in-place candidate's other half: one or the other, by the job's kind
            if name == LOCAL && (pinned || local_off || !runner_job) || only_local && name != LOCAL
            {
                continue;
            }
            if let Some(why) = wrong_arch(name, &r.r.arch) {
                off.push(arch_wait(name, why));
                continue;
            }
            // the user paused it: nothing is given to it, forced or not, until they resume it
            if let Some((why, class)) = self.paused_here(st, name) {
                off.push(refusal(name, why, class, None));
                continue;
            }
            // its state now, computed from its link and its fitness (never a kept copy)
            let Some(state) = st.state_of(name) else {
                continue;
            };
            if let Some(why) = Self::never_there(r, job, q) {
                off.push(refusal(name, why, Class::Never, None));
                continue;
            }
            // the result that it starts from is on one machine, and no other can take its place
            if let Some(on) = q.place.start_on.as_ref().and_then(|s| s.on.as_ref())
                && on != name
            {
                let why = WaitReason::ResultOn(on.clone());
                off.push(refusal(name, why, Class::Never, None));
                continue;
            }
            // the jobs that start from its result run on its machine: it goes where they can run
            if let Some(Err(why)) = users.get(name) {
                off.push(refusal(name, why.clone(), Class::Never, None));
                continue;
            }
            // its last attempt there was told to stop and has not ended: one machine never has two attempts of a job
            if at.is_some()
                && let Some((attempt, until)) = st.attempts.stopping_on(&job.id.0, name)
            {
                let why = WaitReason::LastAttempt { attempt, until };
                off.push(refusal(name, why, Class::Transient, None));
                continue;
            }
            // it refused this job after it started one (a busy thread, slot family, island, output folder, lock, disk or
            // admission): nothing is given to it before a job finishes there, a newer state, a core more free or its new
            // link
            if at.is_some()
                && let Some(why) = r.busy_held.get(&job.id.0)
            {
                off.push(refusal(name, why.clone(), Class::Transient, None));
                continue;
            }
            // it refused this job for a reason that does not end by itself, or for its own state: offered nothing until
            // its state changes (the class is the reason's own: a battery ends by itself)
            if let Some(why) = r.never_held.get(&job.id.0)
                && !(forced && state_refusal(why))
            {
                let class = class_of(why, name, Some(&state));
                off.push(refusal(name, why.clone(), class, None));
                continue;
            }
            // a job goes only to a runner that pulls (a standing pull that the job fits, by the runner's own start rule):
            // the runner's controller is the one that decides it can start one. A call without AT (a move's check) does
            // not need the pull. The health canary is no job of its work: never held off for it.
            // (a runner away has no pull: the filter below says it is away, which is the word that tells the user)
            if let Some(eff) = eff
                && !is_canary(&job.id.0)
                && !matches!(
                    state,
                    RunnerState::Unreachable { .. } | RunnerState::Sleeping { .. }
                )
                && let Some(why) = Self::pull_refusal(st, (name, r), (job, eff), q)
            {
                off.push(refusal(name, why, Class::Transient, None));
                continue;
            }
            // no probe of it has answered this hub yet, so what it lacks is not known: a job that asks for features
            // waits for the answer, and "never" is said of it only once it is in. An away machine is judged as away.
            if !r.probed
                && !job.spec.features.is_empty()
                && !matches!(
                    state,
                    RunnerState::Unreachable { .. } | RunnerState::Sleeping { .. }
                )
            {
                let why = WaitReason::Trust(format!("the hub waits for the answer of {name}"));
                off.push(refusal(name, why, Class::Transient, None));
                continue;
            }
            let missing_bytes = match &inputs {
                Some(f) if !r.synced.contains(&f.input_key) => overlay_bytes(f),
                _ => 0,
            };
            cands.push(Candidate {
                name: name.clone(),
                // this machine's runner takes no transfer and no trust check: the tree is here
                local: name == LOCAL,
                trust: r.r.trust,
                keys_allowed: vec![],
                os: r.r.os,
                // the runner's features are its probe's: a Mac's packages and tools (a missing one waits with its
                // install line), a Linux runner's podman, gpu and kvm
                // before its probe's answer nothing is known to be missing: its state says why it takes no job
                features: if r.probed {
                    advertised(&r.features, &r.r.enabled, &job.spec.project, r.r.trust)
                } else {
                    job.spec.features.clone()
                },
                // `runner upgrade` drains it: no new job until its bundle is swapped
                state: if r.upgrade.is_some() {
                    RunnerState::Draining
                } else {
                    state
                },
                accept: r.r.accept,
                link_bps: None,
                missing_bytes,
                start_s: 0.0,
                wait_s: 0.0,
                speed: 1.0,
                history: history.clone(),
                counts: st.settings_of(name, None).history,
                cloud: None,
            });
        }
        // each candidate waits for its inputs to be made present there, or is refused where they can't be
        self.cost_inputs(st, q, at, &mut cands, &mut off);
        // a move off a frozen runner prefers the runner that has room, for the next attempt only: while that runner can
        // take the job it is the only candidate, and when it can't (down, refused, full) the job goes where it may
        if let Some(t) = &q.place.try_first
            && t.after == q.attempt
            && cands.iter().any(|c| c.name == t.runner)
        {
            cands.retain(|c| c.name == t.runner);
        }
        (cands, off)
    }

    /// Whether JOB is a runner job: a stage of a check (its pack) or an artifact build. It is offered runners only,
    /// this machine's own among them, never this machine's in-place path.
    pub(super) fn is_runner_job(job: &Job, q: &QJob) -> bool {
        q.place.pack.is_some() || job.spec.derived.build.is_some()
    }

    /// Whether this machine's own runner has podman: its probe's `podman` feature (a confined login or a missing
    /// podman leaves it out). The one source of the fact, as for any runner. None: its probe is not in yet (the runner
    /// is linking, or its health check has not passed).
    fn local_podman(st: &Core) -> Option<bool> {
        let r = st.runners.get(LOCAL)?;
        r.probed.then(|| r.features.iter().any(|f| f == "podman"))
    }

    /// Why this machine may not run the container job SPEC: its runner's probe has no podman
    /// ([`Self::local_podman`]). The one rule for it: placement keeps such a job off this machine, and a user's
    /// server, which is never placed, is refused by it. A runner whose probe is not in yet is waited for, and a machine
    /// with no runner of its own has no podman. None: it may, or SPEC is no container job.
    pub(super) fn no_podman_here(
        st: &Core,
        spec: &forseti::JobSpec,
    ) -> Option<(WaitReason, Class)> {
        if !spec.derived.container {
            return None;
        }
        Self::podman_missing(st)
    }

    /// Why this machine can't use podman now: its runner's probe has none ([`Self::local_podman`]), or isn't in yet.
    fn podman_missing(st: &Core) -> Option<(WaitReason, Class)> {
        match (st.runners.contains_key(LOCAL), Self::local_podman(st)) {
            (_, Some(true)) => None,
            (true, None) => Some((
                WaitReason::Trust("this machine's runner has not reported its podman yet".into()),
                Class::Transient,
            )),
            _ => Some((
                WaitReason::Trust("container jobs need podman, none here".into()),
                Class::NeedsUser("drgnx doctor".into()),
            )),
        }
    }

    /// Why runner NAME takes no job at all: the user paused it (`runner pause NAME`; for this machine also `runner switch
    /// --jobs off`), or another runner has its account; read at every try. It ends when the user runs the command it names,
    /// and only then. None: neither.
    pub(super) fn paused_here(&self, st: &Core, name: &str) -> Option<(WaitReason, Class)> {
        let why = if self.paused_in(st, name) {
            WaitReason::PausedByUser
        } else {
            let r = st.runners.get(name)?;
            r.link.account()?;
            let since = match r.link.link() {
                fitness::Link::Down { since } | fitness::Link::Asleep { since } => since,
                fitness::Link::Up => return None,
            };
            WaitReason::DesktopUnreachable { since }
        };
        Some((why, Class::NeedsUser(format!("drgnx runner resume {name}"))))
    }

    /// Whether this machine can take a job now: its jobs are on, its own runner (if it has one) is `Ready`, and it is
    /// not on battery with the user's pause (`runner switch --battery-ok off`). Send mode `heavy` keeps a light
    /// job here only while this holds ([`SendMode::forseti`]); the same facts are read at every try, never kept.
    pub(super) fn local_takes_jobs(&self, st: &Core) -> bool {
        if !self.local.jobs_on() {
            return false;
        }
        let Some(r) = st.runners.get(LOCAL) else {
            return true;
        };
        let (battery_ok, _) = self.local.switches();
        st.state_of(LOCAL) == Some(RunnerState::Ready)
            && (battery_ok || !r.ready.as_ref().is_some_and(|n| n.on_battery))
    }

    /// Why this machine may not take JOB, with how that ends: this machine paused
    /// ([`Self::paused_here`]), a container job without podman here
    /// ([`Self::no_podman_here`]), or an image build it can't make (it needs podman here and, built from the tree,
    /// build-net for the project here: [`Self::build_net_refusal`]). None: it may.
    fn local_refusal(&self, st: &Core, job: &Job, forced: bool) -> Option<(WaitReason, Class)> {
        if let Some(r) = self.paused_here(st, LOCAL) {
            return Some(r);
        }
        if let Some(r) = Self::no_podman_here(st, &job.spec) {
            return Some(r);
        }
        // a plan that adds a copy of an input to this machine must first pass the check the job itself passes (batch 10,
        // item 3b): a job placed here holds for its inputs, and a copy of an image takes minutes of two machines. On battery
        // with `--battery-ok off`, or a heavy job on the light-only machine, the job is never placed here; a forced job
        // passes the battery only.
        let on_battery = st
            .runners
            .get(LOCAL)
            .is_some_and(|r| r.ready.as_ref().is_some_and(|n| n.on_battery));
        if on_battery && !self.local.switches().0 && !forced {
            return Some((WaitReason::OnBattery, Class::Transient));
        }
        let now = crate::clock::wall_secs() as u64;
        if job.spec.heavy() && self.local.light_only_at(now) {
            return Some((WaitReason::LightOnly, Class::Transient));
        }
        if let Some(b) = &job.spec.derived.build
            && b.kind == "image"
        {
            if let Some(r) = Self::podman_missing(st) {
                return Some(r);
            }
            let from_tree = b.image.as_ref().is_none_or(|i| i.digest.is_none());
            let project = &job.spec.project;
            if from_tree
                && let Some(forseti::Unreach::NoGrant { command, lost, .. }) =
                    Self::build_net_refusal(st, LOCAL, project)
            {
                return Some((
                    WaitReason::Trust(words::with_lost(
                        format!(
                            "the image build of {} needs build-net, not granted here",
                            b.name
                        ),
                        lost.as_deref(),
                    )),
                    Class::NeedsUser(command),
                ));
            }
        }
        None
    }

    /// Why runner R never takes JOB (QJOB in the store), whatever its state and its free room: the job's files or its host
    /// stage stay on the user's own runners, or its least memory is over R's ceiling for one job. None: it may.
    fn never_there(r: &Remote, job: &Job, q: &QJob) -> Option<WaitReason> {
        let trust = r.r.trust;
        if trust == RunnerTrust::Shared
            && let Some(why) = &q.shared_why
        {
            return Some(WaitReason::Trust(why.clone()));
        }
        // the pack overlay's files go to the user's own runners only, never to a cloud machine or a shared one
        if q.place.pack_overlay && trust != RunnerTrust::Mine {
            return Some(WaitReason::Trust(
                "its overlay stays on your own runners".into(),
            ));
        }
        // a host stage runs outside a container: on the user's own runners only
        if job.spec.derived.host && trust != RunnerTrust::Mine {
            return Some(WaitReason::Trust(
                "a host stage stays on your own runners".into(),
            ));
        }
        // a refusal, not a wait for memory (R-G 2 part 2)
        crate::runners::local::below_floor(job.spec.mem_mib.min, r.ceiling_mib)
    }

    /// ROW, a machine's refusal for its own state (a pause, a battery), as it holds for JOB (QJOB in the
    /// store): a machine that the job may not go to (its pin, trust, the OS, the send mode, the matrix, its floor) refuses
    /// it for good, so the end of that state could not start the job and the job does not wait for it. SEND and AHEAD are
    /// the placement filter's.
    fn for_job(
        st: &Core,
        job: &Job,
        q: &QJob,
        row: Refusal,
        send: forseti::place::Send,
        ahead: u32,
    ) -> Refusal {
        if row.class == Class::Never {
            return row;
        }
        // a missing feature can come: it is left out too
        let features = job.spec.features.clone();
        match Self::never_takes(st, (job, q), &row.machine, features, send, ahead) {
            Some(why) => refusal(&row.machine, why, Class::Never, None),
            None => row,
        }
    }

    /// Why machine NAME, which offers FEATURES, does not take the job even when it is ready and free. SEND and AHEAD are the
    /// placement filter's.
    pub(super) fn never_takes(
        st: &Core,
        (job, q): (&Job, &QJob),
        name: &str,
        features: Vec<String>,
        send: forseti::place::Send,
        ahead: u32,
    ) -> Option<WaitReason> {
        let local = name == LOCAL;
        // a job that acts in place runs on this machine itself, not on its runner
        let r = st
            .runners
            .get(name)
            .filter(|_| !local || Self::is_runner_job(job, q));
        // the machine with its state left out
        let c = Candidate {
            name: name.into(),
            local,
            trust: r.map_or(RunnerTrust::Mine, |r| r.r.trust),
            keys_allowed: vec![],
            os: r.map_or(if local { Os::Linux } else { job.spec.os }, |r| r.r.os),
            features,
            state: RunnerState::Ready,
            accept: r.map_or(Accept::All, |r| r.r.accept),
            link_bps: None,
            missing_bytes: 0,
            start_s: 0.0,
            wait_s: 0.0,
            speed: 1.0,
            history: vec![],
            counts: st.settings_of(name, None).history,
            cloud: None,
        };
        r.and_then(|r| Self::never_there(r, job, q))
            .or_else(|| forseti::place::filter(job, &c, send, q.place.machines_cell, ahead).err())
    }

    /// The largest cap that any machine that may take job ID (ready, busy, away or paused) gives it: its ceiling less
    /// the runaway margin MARGIN_MIB, or the job's own maximum. None: one of them has not told its ceiling, or none may.
    pub(super) fn most_cap(&self, st: &Core, id: &str, margin_mib: u64) -> Option<u64> {
        let q = st.job(id)?;
        let job = Self::forseti_job(&q);
        let send = q.place.send.forseti(self.local_takes_jobs(st));
        let ahead = st
            .frozen(&q)
            .as_deref()
            .map_or(0, Frozen::commits_not_on_origin);
        let mut most = None;
        for (name, r) in &st.runners {
            let row = refusal(name, WaitReason::DrainWaits, Class::Transient, None);
            if Self::for_job(st, &job, &q, row, send, ahead).class == Class::Never {
                continue;
            }
            let machine = r.ceiling_mib?.saturating_sub(margin_mib);
            most = most.max(Some(forseti::ceiling::hard(
                job.spec.mem_mib.max,
                Some(machine),
            )));
        }
        most
    }

    /// Every machine, this one first, with why it doesn't take JOB (QJOB in the store) now and how that ends: what kept
    /// it off before placement (OFF, as [`Self::for_job`] reads it), else its placement filter, else what the pick met
    /// there (SEEN: admission or the head's reservation here, a runner's room, a drain), else the pick's own reason
    /// (PICKED, with whether this machine could take jobs when it picked). A runner that can't be heard is away for now,
    /// with when it was last heard from. With no runner at all, one that may leave names the command that adds one.
    fn refusals(
        st: &Core,
        job: &Job,
        q: &QJob,
        cands: &[Candidate],
        off: &[Refusal],
        seen: &BTreeMap<String, WaitReason>,
        (picked, local_takes): (&WaitReason, bool),
    ) -> Vec<Refusal> {
        // the send mode the pick read (LOCAL_TAKES: [`Self::local_takes_jobs`])
        let send = q.place.send.forseti(local_takes);
        let ahead = st
            .frozen(q)
            .as_deref()
            .map_or(0, Frozen::commits_not_on_origin);
        let filter = |name: &str| -> Option<WaitReason> {
            let c = cands.iter().find(|c| c.name == name)?;
            forseti::place::filter(job, c, send, q.place.machines_cell, ahead).err()
        };
        let off: Vec<Refusal> = off
            .iter()
            .map(|o| Self::for_job(st, job, q, o.clone(), send, ahead))
            .collect();
        let mut each = vec![];
        if let Some(r) = off.iter().find(|r| r.machine == LOCAL) {
            each.push(r.clone());
        } else {
            let why = filter(LOCAL)
                .or_else(|| seen.get(LOCAL).cloned())
                .unwrap_or_else(|| picked.clone());
            let class = match &why {
                WaitReason::Os(_) | WaitReason::Pinned(_) | WaitReason::NoIsland => Class::Never,
                _ => Class::Transient,
            };
            each.push(refusal(LOCAL, why, class, None));
        }
        for name in st.runners.keys() {
            // this machine's runner is the first entry (above): one row for the machine
            if name == LOCAL {
                continue;
            }
            if let Some(o) = off.iter().find(|o| o.machine == *name) {
                each.push(o.clone());
                continue;
            }
            // one not heard from yet (or away) has no features to judge: it is away, for now
            let state = st.state_of(name);
            if let Some(RunnerState::Unreachable { since } | RunnerState::Sleeping { since }) =
                state
            {
                let at = (since > 0).then_some(since);
                each.push(refusal(
                    name,
                    WaitReason::DesktopUnreachable { since },
                    Class::Transient,
                    at,
                ));
                continue;
            }
            let why = filter(name)
                .or_else(|| seen.get(name).cloned())
                .unwrap_or_else(|| picked.clone());
            let class = class_of(&why, name, state.as_ref());
            each.push(refusal(name, why, class, None));
        }
        // the runner its artifact is on, gone, and any other machine kept off
        for o in off {
            if !each.iter().any(|e| e.machine == o.machine) {
                each.push(o);
            }
        }
        // this machine's own runner is no other machine to send a job to
        if st.runners.keys().all(|n| n == LOCAL)
            && q.place.may_leave()
            && q.place.unregistered.is_none()
        {
            each.push(refusal(
                "runners",
                WaitReason::NoRunner,
                Class::NeedsUser("drgnx runner add HOST".into()),
                None,
            ));
        }
        each
    }

    /// How a start of the job whose slot is SLOT, in IMAGE, would be on C: warm when C's last `ready` lists both.
    /// Unknown on this machine, and on a runner that sent no `ready`.
    fn warmth(
        st: &Core,
        slot: &str,
        image: Option<&str>,
        c: &Candidate,
        pinned: bool,
    ) -> Option<Warmth> {
        if c.local && pinned {
            return None;
        }
        let rd = st.runners.get(&c.name)?.ready.as_ref()?;
        Some(Warmth {
            slot_near: rd.slots.iter().any(|s| s == slot),
            images_present: image.is_some_and(|i| rd.images.iter().any(|x| x == i)),
        })
    }

    /// Places JOB: here (admitted: started), on a runner (offered), or not yet (why). The head's reservation holds a
    /// machine against a job that wouldn't end before the head's start there; that job may still go elsewhere. EFF:
    /// its effective priority, and every job's (EFFS: what the jobs here are lifted to).
    fn place(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        job: &Job,
        (eff, effs): (Priority, &HashMap<JobId, Priority>),
        now: u64,
        t: &mut Ticked,
    ) {
        let id = job.id.0.clone();
        if let Some(why) = Self::whole_machine_waits(st, job) {
            let fx = st.apply(&id, jb::Event::Waits(why), now);
            self.carry(b, st, fx, None, now, &mut t.outcomes);
            return;
        }
        if self.log_not_aside(b, st, &id, now, &mut t.outcomes) {
            return;
        }
        let Some(q) = st.job(&id) else {
            return;
        };
        // a digest its project has not allowed waits for the user's answer on its card
        if q.place.unregistered.is_none()
            && let Some(why) = not_allowed(&st.allow, job, &q.place)
        {
            let fx = st.apply(&id, jb::Event::Waits(Why::Card(why)), now);
            self.carry(b, st, fx, None, now, &mut t.outcomes);
            return;
        }
        let (mut cands, off) = self.candidates(st, job, &q, Some((now, eff)));
        // what the pick met on each machine, for the wait's words
        let mut seen: BTreeMap<String, WaitReason> = BTreeMap::new();
        // a drained machine takes no job but its whole-machine run
        for c in &cands {
            if st.drains.get(&c.name).is_some_and(|j| *j != id) {
                seen.insert(c.name.clone(), WaitReason::DrainWaits);
            }
        }
        cands.retain(|c| st.drains.get(&c.name).is_none_or(|j| *j == id));
        let place = q.place.clone();
        let all = cands.clone();
        let send = q.place.send;
        let local_takes = self.local_takes_jobs(st);
        let inputs = st.frozen(&q);
        let ctx = PlaceCtx {
            eff,
            send: send.forseti(local_takes),
            machines_cell_allows: q.place.machines_cell,
            gates_allowed: false,
            cloud_after_s: CLOUD_AFTER_S,
            now,
            commits_not_on_origin: inputs.as_deref().map_or(0, Frozen::commits_not_on_origin),
        };
        // the pick (with what placement learned and how warm each start would be; no history: the static rule), the
        // head's reservation, then this machine's own admission: held or refused on one machine, the job may still go
        // to another
        let slot = sleipnir::sync::slot::SlotFamily::of(&job.spec).id();
        let image = q.place.image_of(&job.spec).map(String::from);
        let in_place = job.spec.local_only || !Self::is_runner_job(job, &q);
        let warmth = |c: &Candidate| Self::warmth(st, &slot, image.as_deref(), c, in_place);
        let expect =
            |c: &Candidate| forseti::finish_with(job, c, now, &st.learned, warmth(c)).expected_s;
        // the machines the pick passed over after choosing them: refused by admission here
        let mut dropped: Vec<(String, String)> = Vec::new();
        let placed = loop {
            let pick = match forseti::pick_with(job, &cands, &ctx, &st.learned, &warmth) {
                // this machine's candidate of a runner job is its own runner: an offer like any other
                Pick::Local if Self::is_runner_job(job, &q) && !job.spec.local_only => {
                    Pick::Runner(LOCAL.into())
                }
                p => p,
            };
            match pick {
                Pick::Local => {
                    let c = cands.iter().find(|c| c.local).expect("this machine");
                    let e = expect(c);
                    match self.in_place_admit(st, job, &q, effs) {
                        Ok(g) => break Placed::Here(g, e),
                        Err(r) => {
                            // what it waits for is this machine's serve's next `state` or pull: an event
                            dropped.push((LOCAL.into(), wait_text(&r)));
                            seen.insert(LOCAL.into(), r);
                            cands.retain(|c| !c.local);
                        }
                    }
                }
                Pick::Runner(n) => {
                    let c = cands.iter().find(|c| c.name == n).expect("the runner");
                    let warm = warmth(c).is_some_and(Warmth::warm);
                    break Placed::There(n, expect(c), warm);
                }
                Pick::Wait(r) => break Placed::Wait(r),
            }
        };
        let chosen = match &placed {
            Placed::Here(..) => Some(LOCAL),
            Placed::There(n, ..) => Some(n.as_str()),
            Placed::Wait(_) => None,
        };
        let placed_why = chosen.map(|on| {
            let survey = Survey {
                cands: &all,
                ctx: &ctx,
                learned: &st.learned,
                warmth: &warmth,
            };
            why_placed(job, &place, &survey, on, &dropped)
        });
        if q.placed_why != placed_why
            && let Err(e) = st.store.edit(&id, |j| j.placed_why = placed_why)
        {
            tracing::warn!("runners: job {id}: {}", e.message());
        }
        // the machine chosen lacks an input: the job is held there while each is made (artifact placement spec §5.3)
        if let Some(on) = chosen
            && self.hold_inputs(b, st, &id, on, now, &mut t.outcomes)
        {
            return;
        }
        match placed {
            Placed::Here(g, e) => {
                // its room is the store's, kept with its phase: it holds it until its process exits
                let room = jb::Room {
                    reserve_mib: g.reserve_mib,
                    cores: g.cores,
                    expected_s: e,
                    since: now,
                    priority: eff,
                };
                let fx = st.apply(
                    &id,
                    jb::Event::Placed {
                        site: Site::Local,
                        attempt: q.attempt + 1,
                        room: Some(room),
                    },
                    now,
                );
                if st.job(&id).is_none_or(|j| !j.phase.here()) {
                    // the store refused it: it waits as the store says
                    self.carry(b, st, fx, None, now, &mut t.outcomes);
                    return;
                }
                if let Some(rr) = st.runners.get_mut(LOCAL)
                    && self.local.admission() == Admission::Live
                {
                    // the job answers this machine's serve's pull: it is used up, and the serve pulls again when its
                    // next frame fills
                    rr.pull = None;
                    if rr.ready.as_ref().is_some_and(|rd| rd.on_battery) {
                        // only `battery_ok` lets a job start here on battery ([`Self::local_refusal`])
                        self.local.note_battery_run(&id);
                    }
                }
                self.carry(b, st, fx, None, now, &mut t.outcomes);
                t.starts.push(id);
            }
            Placed::There(name, e, warm) => {
                let to = Offer {
                    job,
                    eff,
                    name: &name,
                    expected_s: e,
                    warm,
                };
                self.offer(b, st, to, now, &mut t.outcomes)
            }
            Placed::Wait(r) => {
                let each = Self::refusals(st, job, &q, &all, &off, &seen, (&r, local_takes));
                let fx = st.apply(&id, jb::Event::Waits(Why::Machines(each)), now);
                self.carry(b, st, fx, None, now, &mut t.outcomes);
            }
        }
    }

    /// Job ID waits while the job store's writer is BEHIND: the reason `StoreBehind`, unless it already waits for it.
    fn store_behind(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        behind: jb::Behind,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let waits = st.job(id).is_some_and(|j| {
            matches!(&j.phase, Phase::Ready { why: Why::Machines(each), .. }
                if each.iter().any(|r| matches!(r.reason, WaitReason::StoreBehind { .. })))
        });
        if waits {
            return;
        }
        let why = Why::Machines(vec![refusal(
            LOCAL,
            WaitReason::StoreBehind {
                depth: behind.depth,
                age_ms: behind.age_ms,
            },
            Class::Transient,
            None,
        )]);
        let fx = st.apply(id, jb::Event::Waits(why), now);
        self.carry(b, st, fx, None, now, out);
    }

    /// Why whole-machine run JOB waits before placing: behind P1–P2 work while its drain can't start, then while
    /// anything else still runs on its machine, or while its drain is off after giving up. None for any other job,
    /// and once its machine is empty.
    fn whole_machine_waits(st: &Core, job: &Job) -> Option<Why> {
        if job.spec.lane != (forseti::Lane::Timing { pinned: None }) {
            return None;
        }
        let id = &job.id.0;
        let pinned = match &job.spec.on {
            Some(n) => n.clone(),
            None => LOCAL.to_string(),
        };
        if st.drain_gave_up.contains(id) {
            return Some(Why::DrainGaveUp(pinned));
        }
        let Some((on, _)) = st.drains.iter().find(|(_, j)| *j == id) else {
            return Some(Why::Behind(st.drain_behind.unwrap_or(Priority::P2)));
        };
        let busy = if on == LOCAL {
            st.local_running(&HashMap::new())
                .iter()
                .any(|r| r.id.0 != *id)
        } else {
            st.on_runner_figures(on).iter().any(|(k, _)| *k != id)
        };
        busy.then(|| Why::Drain(on.clone()))
    }

    /// Offers the job of offer O to its runner: a new attempt with a nonce. The runner is the one admitter: it counts
    /// the attempt from its admission, and the hub does not change the budget the runner told.
    fn offer(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        o: Offer<'_>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let Offer {
            job,
            eff,
            name,
            expected_s,
            warm,
        } = o;
        let id = job.id.0.clone();
        let Some(q) = st.job(&id) else { return };
        if !st.runners.contains_key(name) {
            return;
        }
        let attempt = q.attempt + 1;
        let fx = st.apply(
            &id,
            jb::Event::Placed {
                site: Site::Runner(name.into()),
                attempt,
                room: None,
            },
            now,
        );
        // the store refused it: it waits as the store says
        if st
            .job(&id)
            .and_then(|j| j.phase.runner().map(String::from))
            .as_deref()
            != Some(name)
        {
            self.carry(b, st, fx, None, now, out);
            return;
        }
        // what an attempt before it returned (it was shed, or its runner was lost) is not this one's to put back
        if attempt > 1 && !(q.place.writes.is_empty() && q.spec.outputs.is_empty()) {
            let dir = self.exec_root.join(&id);
            for what in ["patch", "outputs"] {
                forget_returned(b, &dir, what);
            }
        }
        let rr = st
            .runners
            .get_mut(name)
            .expect("the runner, there before the placement");
        let grace_s = rr.grace();
        st.on.insert(
            id.clone(),
            OnMachine {
                since: now,
                expected_s,
                need_mib: job.spec.mem_mib.min,
                cores: job.spec.cores.min,
                in_place: warm,
            },
        );
        let r = JobRef {
            job: id.clone(),
            attempt,
            nonce: nonce(b),
        };
        st.attempts.step(
            now,
            AEvent::Placed {
                job: id.clone(),
                attempt: r.attempt,
                nonce: r.nonce,
                runner: name.into(),
                grace_s,
                restartable: job.spec.restartable,
            },
        );
        // the deploy key that the runner's fetch may need is asked for now, so it is here when the runner asks for the
        // commit; never for a runner that gets no key
        if let Some(origin) = &q.place.origin_key
            && st.frozen_of(&id).is_some()
            && st
                .runners
                .get(name)
                .is_some_and(|rr| rr.r.trust != RunnerTrust::Shared)
        {
            self.keys
                .may_want(&id, origin, runstav::methods::runners::KeyPurpose::Origin);
        }
        // the route of its log, before the offer that leads to its start: no log comes before it
        st.refresh_routes(&id);
        if let Some(rr) = st.runners.get(name) {
            // a requeue of a job whose suite selects rows runs only the rows without a result
            let cpu = st.cpu_limit_on(&job.spec, name, rr.r.os);
            let mut spec = offer_spec(&job.spec, &q.place, st.rows.get(&id), cpu);
            // the runner checks a pull against the project's `image` list again: the list as it is now, not as it was when
            // the check was planned (a job that waited for the user's allow was refused there). A tree of no registered
            // project has no list here
            if spec.project != ProjectId::default()
                && let Some(pull) = spec.derived.build.as_mut().and_then(|b| b.image.as_mut())
            {
                pull.allow = st.allow.list(&spec.project, "image");
            }
            // and the attempt keeps that box: a time out ends the job naming it
            st.attempts.boxed(&r, spec.timeout_s);
            rr.session.send(Frame::Job {
                r: r.clone(),
                spec: Box::new(spec),
                priority: eff,
                input_key: q.input.clone().unwrap_or_default(),
                // the runner sizes the grant and its start gap from the job's history there
                expected: Some(st.expected_on(&job.spec, name)).filter(Expected::known),
                est: st.estimate_on(
                    &job.spec,
                    q.place.sizing.as_ref(),
                    name,
                    q.evictions,
                    !q.oom_grants.is_empty(),
                ),
                // the head's word goes with `no-job`, and with a job that answers the head's own pull
                head: None,
            });
        }
        // the job answers the pull: it is used up, and the runner pulls again when it fills
        if let Some(rr) = st.runners.get_mut(name) {
            rr.pull = None;
            rr.prio_told.insert(id.clone(), (r.attempt, eff));
        }
        Self::put_attempts(st, &id);
        // the offer leaves after the ack of the batch that holds the job's `Starting`; once it is out, the job is offered
        // and its start acknowledged (in the gate, after the offer's send: one gate, in order)
        let (started, on) = (id.clone(), Site::Runner(name.into()));
        st.gate
            .push(Box::new(move |b, q, st| q.started_in(b, st, &started, &on)));
        self.carry(b, st, fx, None, now, out);
    }
}

/// The spec an offer carries for a job of SPEC placed as PLACE says: the attempt's spec ([`attempt_spec`], the rows of a
/// suite that selects them), the CPU limit of the progress guard from the job's history there (CPU_S; its wall is the
/// job's time box), and whether the job was started past its soft holds (`jobs start --force`), which the runner's
/// admission reads.
pub(super) fn offer_spec(
    spec: &JobSpec,
    place: &Placement,
    rows: Option<&Rows>,
    cpu: Option<forseti::history::CpuLimit>,
) -> JobSpec {
    let mut out = attempt_spec(spec, place.suite.as_ref(), rows);
    out.derived.cpu_s = cpu.map(|c| c.limit_s);
    out.derived.cpu_runs = cpu.map_or(0, |c| c.runs);
    out.derived.forced = place.forced_by.is_some();
    out
}

/// An offer of JOB (at its effective priority EFF) to runner NAME, where it is expected to take EXPECTED_S (from a WARM
/// start or not): what [`Queue::offer`] sends.
struct Offer<'a> {
    job: &'a Job,
    eff: Priority,
    name: &'a str,
    expected_s: f64,
    warm: bool,
}

/// What a placement looked at: the candidate machines CANDS, its context, what it learned of jobs' times, and each
/// candidate's warmth.
struct Survey<'a> {
    cands: &'a [Candidate],
    ctx: &'a PlaceCtx,
    learned: &'a Learned,
    warmth: &'a dyn Fn(&Candidate) -> Option<Warmth>,
}

/// Why JOB (placed as PLACE says) went to CHOSEN and not elsewhere, in words: "pinned by you" (or "pinned by its
/// starter") when its machine was named. Otherwise CHOSEN's estimate first, then each other machine of the survey's
/// CANDS: why it was passed over (DROPPED: held for the head or refused by admission; else its filter's refusal), or
/// its estimate ("r1: about 4 min, warm cache; local: every job slot of the machine is in use").
fn why_placed(
    job: &Job,
    place: &Placement,
    s: &Survey<'_>,
    chosen: &str,
    dropped: &[(String, String)],
) -> String {
    let Survey {
        cands,
        ctx,
        learned,
        warmth,
    } = *s;
    if place.machine != Machine::Auto {
        return match (&place.moved_by, place.by_user) {
            // an agent's move names the agent (the user's is "pinned by you")
            (Some(by), _) if by != USER => format!("moved by {by}"),
            (_, true) => "pinned by you".into(),
            _ => "pinned by its starter".into(),
        };
    }
    let estimate = |c: &Candidate| {
        let w = warmth(c);
        let total = forseti::finish_with(job, c, ctx.now, learned, w).total_s;
        let warm = if w.is_some_and(Warmth::warm) {
            ", warm cache"
        } else {
            ""
        };
        format!("about {:.0} min{warm}", (total / 60.0).ceil().max(1.0))
    };
    let mut parts: Vec<String> = cands
        .iter()
        .filter(|c| c.name == chosen)
        .map(|c| format!("{chosen}: {}", estimate(c)))
        .collect();
    for c in cands.iter().filter(|c| c.name != chosen) {
        let why = dropped
            .iter()
            .find(|(n, _)| *n == c.name)
            .map(|(_, w)| w.clone())
            .or_else(|| {
                let ahead = ctx.commits_not_on_origin;
                forseti::place::filter(job, c, ctx.send, ctx.machines_cell_allows, ahead)
                    .err()
                    .map(|r| wait_text(&r))
            })
            .unwrap_or_else(|| estimate(c));
        parts.push(format!("{}: {why}", c.name));
    }
    parts.join("; ")
}

/// Where a placement put a job: here with its grant, or on a runner, each with the time it is expected to take there
/// (and on a runner whether the start is warm); or not yet, and why.
enum Placed {
    Here(forseti::Grant, f64),
    There(String, f64, bool),
    Wait(WaitReason),
}

/// The features a Linux runner offers a job of PROJECT: what its probe found, except `kvm`, `udmabuf` and
/// `nested-containers`, plus the opt-ins ENABLED for `(feature, PROJECT)` (D2): `sandbox` always, `udmabuf` and `render`
/// when the probe found the device or a GPU, `nested-containers` when the probe offers it, only on a `mine` runner.
/// `kvm` on a `mine` runner stays a probe fact for every project; on a `my-cloud` or `shared` one it needs the hub's
/// opt-in for PROJECT **and** the runner's own, which its probe lists as `kvm-for:PROJECT` (its `runner.conf`).
pub(super) fn advertised(
    probed: &[String],
    enabled: &BTreeSet<(Feature, ProjectId)>,
    project: &ProjectId,
    trust: RunnerTrust,
) -> Vec<String> {
    let has = |d: &str| probed.iter().any(|x| x == d);
    // the runner's own offer of `nested-containers` is a probe fact, never a feature by itself (below)
    let mut f: Vec<String> = probed
        .iter()
        .filter(|p| {
            !matches!(p.as_str(), "kvm" | "udmabuf" | "nested-containers")
                && !p.starts_with("kvm-for:")
        })
        .cloned()
        .collect();
    let on = |feature: Feature| enabled.contains(&(feature, project.clone()));
    if has("kvm")
        && (trust == RunnerTrust::Mine || (on(Feature::Kvm) && has(&format!("kvm-for:{project}"))))
    {
        f.push("kvm".into());
    }
    if trust == RunnerTrust::Mine {
        for (feature, device) in [
            (Feature::Sandbox, None),
            (Feature::Udmabuf, Some("udmabuf")),
            (Feature::Render, Some("gpu")),
            (Feature::Ptrace, None),
            // the runner's probe says it offers it (rootless, user namespaces, subuids, a new kernel, not turned off)
            (Feature::NestedContainers, Some("nested-containers")),
        ] {
            if on(feature) && device.is_none_or(has) {
                f.push(feature.name().into());
            }
        }
    }
    f
}

/// The bytes of F's overlay and extras: what a runner that never synced these inputs lacks at least.
fn overlay_bytes(f: &Frozen) -> u64 {
    f.manifest
        .iter()
        .chain(&f.extras)
        .map(|e| match e {
            ManifestEntry::File { size, .. } => *size,
            ManifestEntry::Deleted { .. } => 0,
        })
        .sum()
}

/// The jobs EFFECTS are about.
pub(super) fn jobs_of(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Verdict { job, .. }
            | Effect::Requeue { job, .. }
            | Effect::Lost { job }
            | Effect::ResumeLog { job, .. }
            | Effect::KeepLate { job, .. } => Some(job.clone()),
            Effect::SendCancel { r, .. } => Some(r.job.clone()),
            Effect::Ignore { .. } | Effect::SendDone { .. } => None,
        })
        .collect()
}

/// What a queued job's PHASE waits for, in words (a held one's need or path, a ready one's reason).
pub(super) fn waits(phase: &Phase) -> String {
    match phase {
        Phase::Ready { why, .. } => jb::render::why(why),
        p => jb::render::phase(p),
    }
}

/// A running job of the local runner's, expected to take EXPECTED_S seconds (its room's).
pub(super) fn running(
    id: &str,
    eff: Priority,
    now: u64,
    reserve_mib: u64,
    cores: u32,
    expected_s: f64,
) -> RunningJob {
    RunningJob {
        id: JobId(id.into()),
        priority: eff,
        started: now,
        reserve_mib,
        current_mib: 0,
        cores,
        expected: Expected {
            minutes: expected_s / 60.0,
            cpu: f64::from(cores),
            mem_p95_mib: None,
            io_p95_mbps: None,
        },
        restartable: true,
        evicted_once: false,
        long_build: false,
    }
}
