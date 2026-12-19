use super::*;

impl Queue {
    /// The test seam that counts this queue's ticks and holds one.
    #[cfg(any(test, feature = "test-support"))]
    pub fn tick_gate(&self) -> watch::TickGate {
        self.watch.gate.clone()
    }

    /// What the jobs that run here use now, from their slices, and what this machine's ladder decides on it (the jobs to
    /// stop and requeue, the jobs to freeze, the jobs to let go on): the owner reads it on the interval of the sample,
    /// only while a job runs here ([`super::wake::Clock::sampling`]). Admission's budget and eviction read the use.
    pub(super) fn sample_in(&self, b: &saman::Blocking, st: &mut Core, now: u64) -> Ticked {
        let mut t = Ticked::default();
        let key = st.wake_key();
        self.count_local_use(b, st);
        let live = st.store.live_arcs();
        let all: Vec<Job> = live.iter().map(|j| Self::forseti_job(j)).collect();
        let eff = Self::effective_in(st, &all);
        // this machine's ladder: in danger our newest job here stops and is requeued (the user's own load)
        // and a job within its reservation is frozen, never stopped, for other programs' load (the user's ruling,
        // 2026-12-14: our jobs give way); the job store decides it, and a job it holds frozen is not weighed again
        let frozen_here = Self::frozen_here(st);
        let running: Vec<_> = st
            .local_running(&eff)
            .into_iter()
            .filter(|r| !frozen_here.contains(&r.id.0))
            .collect();
        let looked = self.local.ladder(b, &running, st.last_local_start, now);
        self.apply_local_ladder(b, st, looked, now, &mut t);
        // what the ladder ended or froze, and the memory the jobs use now, may let a waiting job in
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
        st.sync_inputs();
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
        let jobs: std::collections::BTreeSet<String> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::ResumeLog { job, .. }
                | Effect::Requeue { job, .. }
                | Effect::Lost { job }
                | Effect::Verdict { job, .. } => Some(job.clone()),
                _ => None,
            })
            .collect();
        self.apply(b, st, effects, now, &mut t.outcomes);
        for job in jobs {
            Self::put_attempts(st, &job);
        }
        // what ended outside a tick (a release, a stop, a need's cascade at entry) is told now
        t.outcomes.append(&mut st.outbox);
        // the store's retention (the old ended jobs and every table that grows beside them), at the first tick and once a
        // day, by the bounds the settings say now
        if now.saturating_sub(st.store_pruned) >= 24 * 3600 {
            st.store_pruned = now;
            let bounds = st.retention.as_ref().map_or_else(Default::default, |r| r());
            if let Err(e) = st.store.retain(bounds, now) {
                tracing::warn!("runners: the job store's retention: {}", e.message());
            }
        }
        let names: Vec<String> = st.runners.keys().cloned().collect();
        for name in names {
            self.health(b, st, &name, now);
        }
        // the clock: deadlines of waits, the stop waits, the graces of detached attempts: only the jobs whose time has
        // come are looked at ([`jb::Store::run_due`])
        let ctx = st.ctx_local(now);
        match st.store.run_due(&ctx) {
            Ok(fx) => self.carry(b, st, fx, None, now, &mut t.outcomes),
            Err(e) => tracing::warn!("runners: the job store's clock: {}", e.message()),
        }
        // and the local disk, every ten minutes (a pass comes at each event, so the first one that is due after the ten
        // minutes runs it): the runner's guard in process, its report into the register
        if now >= st.local_disk_next {
            st.local_disk_next = now + LOCAL_DISK_EVERY_S;
            let pins = Self::disk_pins(st, LOCAL);
            if let Some((report, done)) = self.local.disk_pass(b, &pins, now) {
                st.disk.report(LOCAL, &report, now);
                self.tell_disk_notices(st);
                if !done.is_empty() {
                    let each: Vec<(String, Option<String>, String)> = done
                        .iter()
                        .map(|d| (d.id.clone(), d.refused.clone(), d.why.text()))
                        .collect();
                    self.evicted_copies(b, st, LOCAL, &each, now);
                    st.disk.evicted(LOCAL, None, &done);
                }
            }
            // the hub's own producers (§2.1's sources), on the hub folder's file system
            if let Ok(df) = sleipnir::sync::guard::df(b, &self.exec_root) {
                // what runs is the job store's to say: a live job's folder is an active pin of the pass
                let active: std::collections::BTreeSet<String> = st
                    .store
                    .live_arcs()
                    .into_iter()
                    .map(|j| j.id.clone())
                    .collect();
                let policy = st.disk.hub_policy(df.total, None);
                st.disk.run_sources(b, df, &policy, &active, now);
            }
        }
        // the clock work above may have changed what placement reads (a grace that ended, a deadline, a health check
        // that made a canary): then it places in this pass, else only what a message asked for does
        place |= !t.outcomes.is_empty() || st.wake_key() != key;
        if !place {
            return t;
        }
        // what the jobs here use now, from their slices: admission's budget reads it
        self.count_local_use(b, st);
        // each pass finds afresh whether a job waits for this machine's own admission ([`Core::local_wait`])
        st.local_wait = false;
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
        // a runner's wait row for a job that is no longer queued for it goes now: the hub's word is the event
        self.withdraw_waits(st, &queued);
        // a consumer lifts what it needs, queued or running: eviction reads a running job's priority (each look at
        // the jobs here lifts it, [`Core::local_running`])
        let all: Vec<Job> = st
            .store
            .live_arcs()
            .iter()
            .map(|j| Self::forseti_job(j))
            .collect();
        let eff = Self::effective_in(st, &all);
        Self::drains(st, &eff, now);
        t.evict = self.drain_evict(b, st, &eff, now, &mut t.outcomes);
        if queued.is_empty() {
            // jobs that all wait for others still ask for their artifacts now
            self.look_ahead(b, st, now);
            Self::tell_head(st, None);
            return t;
        }
        // the writer is behind (M12): no new start is decided until it catches up; each queued job waits with the reason,
        // written once per episode (a write each tick would put the writer further behind)
        let behind = st.store.behind();
        // the writer's ack that catches it up is the event that places these again ([`Msg::Acked`])
        st.behind_hold = behind.holds_starts();
        if st.behind_hold {
            for job in &queued {
                self.store_behind(b, st, &job.id.0, behind, now, &mut t.outcomes);
            }
            Self::tell_head(st, None);
            return t;
        }
        // the order reads each job's history (its runs on this machine, else anywhere)
        let expected: HashMap<JobId, Expected> = queued
            .iter()
            .map(|j| (j.id.clone(), st.expected_on(&j.spec, LOCAL)))
            .collect();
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
        st.reservation = self.head_reservation(b, st, &order, &by_id, &eff, now);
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
        let need = st.reservation.as_ref().map(|r| need_of(by_id[&r.job]));
        Self::tell_head(st, need);
        st.reservation = None;
        t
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
        st.drain_behind = live
            .iter()
            .filter(|j| !whole(j))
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
                st.on
                    .iter()
                    .filter(|(k, o)| o.machine == on && **k != whole && upkeep(st, k))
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

    /// The head still waits after this tick's placing, reserved on a runner (NEED: its need): that runner hears it in
    /// a `head` frame, so a grow there leaves the head its room; a runner that held it before and doesn't now hears
    /// `at` 0. A runner hears it again only when it changes, or after its next hello.
    fn tell_head(st: &mut Core, need: Option<forseti::Need>) {
        let on = st
            .reservation
            .as_ref()
            .filter(|r| st.runners.contains_key(&r.machine))
            .zip(need)
            .map(|(r, n)| (r.machine.clone(), r.at, n));
        let told = on.as_ref().map(|(m, at, n)| (m.clone(), *at, n.mem_mib));
        if told == st.head_told {
            return;
        }
        if let Some((was, ..)) = st.head_told.take()
            && on.as_ref().is_none_or(|(m, ..)| *m != was)
            && let Some(rr) = st.runners.get(&was)
        {
            rr.session.send(Frame::Head {
                at: 0,
                mem_mib: 0,
                cpu: 0.0,
            });
        }
        if let Some((m, at, n)) = &on
            && let Some(rr) = st.runners.get(m)
        {
            rr.session.send(Frame::Head {
                at: *at,
                mem_mib: n.mem_mib,
                cpu: n.cpu,
            });
        }
        st.head_told = told;
    }

    /// The head's reservation this tick (`forseti::backfill::reservation`): the first queued job of the highest
    /// effective priority, when it fits none of the machines that may take it now, reserves the one where it can start
    /// soonest, from the expected ends of what runs there. Each machine's budget is its own: this machine's from its
    /// probe (none when it admits by count), a runner's from its last `ready`; a runner that sent none isn't counted.
    fn head_reservation(
        &self,
        b2: &saman::Blocking,
        st: &Core,
        order: &[JobId],
        by_id: &HashMap<&JobId, &Job>,
        eff: &HashMap<JobId, Priority>,
        now: u64,
    ) -> Option<forseti::backfill::Reservation> {
        let needs: Vec<(JobId, forseti::Need)> = order
            .iter()
            .map(|id| (id.clone(), need_of(by_id[id])))
            .collect();
        let prio = |j: &JobId| eff.get(j).copied().unwrap_or(Priority::P5);
        let highest = needs.iter().map(|(j, _)| prio(j)).max()?;
        let head_id = &needs.iter().find(|(j, _)| prio(j) == highest)?.0;
        let head = by_id[head_id];
        let q = st.job(&head.id.0)?;
        // a runner in its gap between starts still holds the head's reservation: the gap is seconds
        let (cands, _) = self.candidates(st, head, &q, None);
        let (mut machines, mut ends) = (vec![], HashMap::new());
        let local_takes = self.local_takes_jobs(st);
        // only whether it passes: the commits ahead change a refusal's words, never the verdict
        for c in cands.iter().filter(|c| {
            forseti::filter(
                head,
                c,
                q.place.send.forseti(local_takes),
                q.place.machines_cell,
                0,
            )
            .is_ok()
        }) {
            if c.local && (head.spec.local_only || !Self::is_runner_job(head, &q)) {
                let running = st.local_running(eff);
                for rj in &running {
                    let end = forseti::expected_end(rj.started, rj.expected.minutes * 60.0);
                    ends.insert(rj.id.clone(), end);
                }
                machines.extend(self.local.state(b2, &running, st.last_local_start, now));
            } else if let Some(rd) = st.runners.get(&c.name).and_then(|r| r.ready.as_ref()) {
                let mut running = vec![];
                for (id, o) in st.on.iter().filter(|(_, o)| o.machine == c.name) {
                    ends.insert(
                        JobId(id.clone()),
                        forseti::expected_end(o.since, o.expected_s),
                    );
                    running.push(o.running(id, st.held_mib(id, o)));
                }
                // what the runner holds for a job the hub does not know (it restarted since): counted too, from the
                // runner's own word, at the default length
                if let Some(room) = st.runners.get(&c.name).and_then(|r| r.room.as_ref()) {
                    for h in room.held.iter().filter(|h| !st.on.contains_key(&h.job)) {
                        let id = JobId(h.job.clone());
                        ends.insert(
                            id.clone(),
                            forseti::expected_end(now, forseti::history::DEFAULT_MINUTES * 60.0),
                        );
                        running.push(unknown_held(&id, h.reserve_mib, now));
                    }
                }
                machines.push((runner_state(&c.name, now, running), rd.budget));
            }
        }
        let m: Vec<(&forseti::MachineState, forseti::Budget)> =
            machines.iter().map(|(m, b)| (m, *b)).collect();
        forseti::reservation(&needs, eff, &m, &ends).filter(|r| r.at > now)
    }

    /// The wait rows (a job a runner refused for room, in its last `room`) of jobs that are not queued for that runner now:
    /// stopped, ended, running elsewhere, or pinned to another machine (a move). The runner is told with a `cancel` of the job
    /// (no attempt of it is there, so it withdraws the refusal and its timer ends), and the row leaves the hub's view of
    /// the room at once, so no later pass tells it again; the runner's next `room` is the truth. One owner of a wait row:
    /// the runner, and it drops the row at the hub's word.
    fn withdraw_waits(&self, st: &mut Core, queued: &[Job]) {
        let mut dead: Vec<(String, String)> = vec![];
        for (name, r) in &st.runners {
            let Some(room) = &r.room else { continue };
            // a refusal the room holds as a wait row (its gate) or as wanted (kept until the job is admitted: the running jobs
            // give memory back for it): the runner ends either at the hub's word, so a job that left leaves neither
            let gone = room.withdrawals(|job_id| {
                queued
                    .iter()
                    .find(|j| j.id.0 == job_id)
                    .zip(st.job(job_id))
                    .is_some_and(|(job, q)| {
                        let (cands, off) = self.candidates(st, job, &q, None);
                        if off
                            .iter()
                            .any(|f| f.machine == *name && matches!(f.class, Class::Never))
                        {
                            return false;
                        }
                        // the pin of a move (and the other filters the pick reads) leaves this runner out
                        let send = q.place.send.forseti(self.local_takes_jobs(st));
                        let ahead = st
                            .frozen(&q)
                            .as_deref()
                            .map_or(0, Frozen::commits_not_on_origin);
                        cands.iter().find(|c| c.name == *name).is_some_and(|c| {
                            forseti::place::filter(job, c, send, q.place.machines_cell, ahead)
                                .is_ok()
                        })
                    })
            });
            dead.extend(gone.into_iter().map(|job| (name.clone(), job)));
        }
        for (name, job) in dead {
            let Some(r) = st.runners.get_mut(&name) else {
                continue;
            };
            if let Some(room) = r.room.as_mut() {
                room.waits.retain(|w| w.job != job);
                room.wanted.retain(|w| w.job != job);
            }
            r.session.send(Frame::Cancel {
                r: JobRef {
                    job,
                    attempt: 0,
                    nonce: Nonce([0; 16]),
                },
            });
        }
    }

    /// Why a runner with ROOM (its last `room`, none until it has told one) may not be offered JOB, which needs at least MIN_MIB
    /// of memory and DISK_NEED_MIB of disk, if it may not. What the runner said JOB needs there counts when it is more.
    pub(super) fn room_refusal(
        room: Option<&forseti::attempt::RoomView>,
        job: &str,
        min_mib: u64,
        disk_need_mib: u64,
    ) -> Option<WaitReason> {
        // no room told yet (a runner says it at its first read, in its hello): the runner, the one admitter, decides
        let room = room?;
        if room.stopped {
            return Some(WaitReason::LadderStop);
        }
        // its disk, as the runner measured it, does not cover the job: no pass that runs there is a reason to wait, only
        // the free space is
        if let Some(why) = room.disk_hold(job, disk_need_mib) {
            return Some(why);
        }
        (!room.offerable_job(job, min_mib)).then(|| WaitReason::NoRoom {
            need_mib: room
                .waits
                .iter()
                .find(|w| w.job == job)
                .map_or(min_mib, |w| w.need_mib.max(min_mib)),
            free_mib: room.free_mib,
        })
    }

    /// The machines that might take JOB (QJOB in the store): this machine (a keyed job's keys reach it through the
    /// hub's key socket, `exec::keys`), then every runner, but a `shared` one its overlay may not reach; each waits the
    /// time its inputs take to be made present there, and one where an input can't be is kept off
    /// ([`Self::cost_inputs`]). The second value is every machine kept off before placement, each with its refusal. Each runner's transfer counts its overlay's bytes unless an attempt there synced these inputs
    /// before. The hub does not judge memory here: the runner is the one admitter, and a refusal it made is held by
    /// its room: a runner whose last `room` does not cover the job's minimum is not offered it (a call with no AT, the
    /// head's reservation, ignores that).
    pub(super) fn candidates(
        &self,
        st: &Core,
        job: &Job,
        q: &QJob,
        at: Option<u64>,
    ) -> (Vec<Candidate>, Vec<Refusal>) {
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
                cloud: None,
            });
        }
        let mut off = vec![];
        let never = |m: &str, why: String| refusal(m, WaitReason::Trust(why), Class::Never, None);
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
        } else if let Some(why) = not_allowed(&st.allow, job) {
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
            if r.r.trust == RunnerTrust::Shared
                && let Some(why) = &q.shared_why
            {
                off.push(never(name, why.clone()));
                continue;
            }
            // the pack overlay's files go to the user's own runners only, never to a cloud machine or a shared one
            if q.place.pack_overlay && r.r.trust != RunnerTrust::Mine {
                off.push(never(name, "its overlay stays on your own runners".into()));
                continue;
            }
            // a host stage runs outside a container: on the user's own runners only
            if job.spec.derived.host && r.r.trust != RunnerTrust::Mine {
                off.push(never(name, "a host stage stays on your own runners".into()));
                continue;
            }
            // it said the gap between starts is not over: a timed wait on this machine, offered nothing before it ends
            if let Some(now) = at
                && r.gap_until > now
            {
                off.push(refusal(
                    name,
                    WaitReason::Gap {
                        secs: r.gap_until - now,
                    },
                    Class::Transient,
                    None,
                ));
                continue;
            }
            // it refused this job for full probe slots: offered nothing before a probe ends there or its link is new
            if !forced && let Some(why) = r.probe_held.get(&job.id.0) {
                off.push(refusal(name, why.clone(), Class::Transient, None));
                continue;
            }
            // the runner's last room does not cover the job (or it admits nothing): offered nothing before a newer room
            // does. The runner is the one admitter; this is its word, never the hub's count. A call without AT (the head's
            // reservation, a move's check) still counts the runner: the head waits there, and its reservation keeps the room
            // from the jobs behind it. The health canary is no job of its work: never held off for it.
            if at.is_some()
                && !is_canary(&job.id.0)
                && let Some(why) = Self::room_refusal(
                    r.room.as_ref(),
                    &job.id.0,
                    job.spec.mem_mib.min,
                    u64::from(job.spec.disk_gib) * 1024,
                )
            {
                off.push(refusal(name, why, Class::Transient, None));
                continue;
            }
            // it refused this job for a pressure over its limit: offered nothing before a `ready` reads it under
            if at.is_some()
                && !forced
                && let Some(why) = r.pressure_held.get(&job.id.0)
            {
                off.push(refusal(name, why.clone(), Class::Transient, None));
                continue;
            }
            // it refused this job for a busy thread, slot family, island, output folder or admission: offered nothing
            // before a job finishes there, a newer room, a core more free or its new link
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
                let class = class_of(why, name, Some(&r.state));
                off.push(refusal(name, why.clone(), class, None));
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
                features: advertised(&r.features, &r.enabled, &job.spec.project, r.r.trust),
                // `runner upgrade` drains it: no new job until its bundle is swapped
                state: if r.upgrade.is_some() {
                    RunnerState::Draining
                } else {
                    r.state.clone()
                },
                accept: r.r.accept,
                link_bps: None,
                missing_bytes,
                start_s: 0.0,
                wait_s: 0.0,
                speed: 1.0,
                history: history.clone(),
                cloud: None,
            });
        }
        // each candidate waits for its inputs to be made present there, or is refused where they can't be
        self.cost_inputs(st, job, at, &mut cands, &mut off);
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

    /// Why this machine takes no job at all: the user switched its jobs off (`runner switch --jobs off`), read at every
    /// try. It ends when the user runs the command it names, and only then. None: the switch is on.
    pub(super) fn jobs_off_here(&self) -> Option<(WaitReason, Class)> {
        (!self.local.jobs_on()).then(|| {
            (
                WaitReason::JobsOff,
                Class::NeedsUser("ratatoskr runner switch --jobs on".into()),
            )
        })
    }

    /// Whether this machine can take a job now: its jobs are on, its own runner (if it has one) is `Ready`, and it is
    /// not on battery unless the user allowed that (`runner switch --battery-ok on`). Send mode `heavy` keeps a light
    /// job here only while this holds ([`SendMode::forseti`]); the same facts are read at every try, never kept.
    pub(super) fn local_takes_jobs(&self, st: &Core) -> bool {
        if !self.local.jobs_on() {
            return false;
        }
        let Some(r) = st.runners.get(LOCAL) else {
            return true;
        };
        let (battery_ok, _, _) = self.local.switches();
        matches!(r.state, RunnerState::Ready)
            && (battery_ok || !r.ready.as_ref().is_some_and(|n| n.on_battery))
    }

    /// Why this machine may not take JOB, with how that ends: this machine's jobs switched off
    /// ([`Self::jobs_off_here`]), a container job without podman here
    /// ([`Self::no_podman_here`]), or an image build it can't make (it needs podman here and, built from the tree,
    /// build-net for the project here: [`Self::build_net_refusal`]). None: it may.
    fn local_refusal(&self, st: &Core, job: &Job, forced: bool) -> Option<(WaitReason, Class)> {
        if let Some(r) = self.jobs_off_here() {
            return Some(r);
        }
        if let Some(r) = Self::no_podman_here(st, &job.spec) {
            return Some(r);
        }
        // a plan that adds a copy of an input to this machine must first pass the check the job itself passes (batch 10,
        // item 3b): a job placed here holds for its inputs, and a copy of an image takes minutes of two machines. On battery
        // without `--battery-ok`, or a heavy job on the light-only machine, the job is never placed here; a forced job
        // passes the battery only.
        let on_battery = st
            .runners
            .get(LOCAL)
            .is_some_and(|r| r.ready.as_ref().is_some_and(|n| n.on_battery));
        if on_battery && !self.local.switches().0 && !forced {
            return Some((WaitReason::OnBattery, Class::Transient));
        }
        let now = crate::clock::wall_secs() as u64;
        if job.spec.heavy() && self.local.fallback_limits().light_only_at(now) {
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
                && let Some(forseti::Unreach::NoGrant { command, .. }) =
                    Self::build_net_refusal(st, LOCAL, project)
            {
                return Some((
                    WaitReason::Trust(format!(
                        "the image build of {} needs build-net, not granted here",
                        b.name
                    )),
                    Class::NeedsUser(command),
                ));
            }
        }
        None
    }

    /// Every machine, this one first, with why it doesn't take JOB (QJOB in the store) now and how that ends: what kept
    /// it off before placement (OFF), else its placement filter, else what the pick met there (SEEN: admission or the
    /// head's reservation here, a runner's room, a drain), else the pick's own reason (PICKED, with whether this machine
    /// could take jobs when it picked). A runner that can't be
    /// heard is away for now, with when it was last heard from. With no runner at all, one that may leave names the
    /// command that adds one.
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
        for (name, r) in &st.runners {
            // this machine's runner is the first entry (above): one row for the machine
            if name == LOCAL {
                continue;
            }
            if let Some(o) = off.iter().find(|o| o.machine == *name) {
                each.push(o.clone());
                continue;
            }
            // one not heard from yet (or away) has no features to judge: it is away, for now
            if let RunnerState::Unreachable { since } | RunnerState::Sleeping { since } = r.state {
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
            let class = class_of(&why, name, Some(&r.state));
            each.push(refusal(name, why, class, None));
        }
        // the runner its artifact is on, gone, and any other machine kept off
        for o in off {
            if !each.iter().any(|e| e.machine == o.machine) {
                each.push(o.clone());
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
                Class::NeedsUser("ratatoskr runner add HOST".into()),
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
        let Some(q) = st.job(&id) else {
            return;
        };
        // a digest its project has not allowed waits for the user's answer on its card
        if q.place.unregistered.is_none()
            && let Some(why) = not_allowed(&st.allow, job)
        {
            let fx = st.apply(&id, jb::Event::Waits(Why::Card(why)), now);
            self.carry(b, st, fx, None, now, &mut t.outcomes);
            return;
        }
        let (mut cands, off) = self.candidates(st, job, &q, Some(now));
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
        let local_forced = q.place.forced_by.is_some();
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
        let image = q.place.image.clone();
        let in_place = job.spec.local_only || !Self::is_runner_job(job, &q);
        let warmth = |c: &Candidate| Self::warmth(st, &slot, image.as_deref(), c, in_place);
        let expect =
            |c: &Candidate| forseti::finish_with(job, c, now, &st.learned, warmth(c)).expected_s;
        let held = |c: &Candidate| {
            // a job started past its soft holds passes the head's reservation
            if local_forced {
                return None;
            }
            let r = st.reservation.as_ref();
            forseti::head_protection(&job.id, eff, &c.name, expect(c), r, now).err()
        };
        // the machines the pick passed over after choosing them: held for the head, or refused by admission here
        let mut dropped: Vec<(String, String)> = Vec::new();
        let mut local_waits = false;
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
                    if let Some(why) = held(c) {
                        dropped.push((LOCAL.into(), wait_text(&why)));
                        seen.insert(LOCAL.into(), why);
                        cands.retain(|c| !c.local);
                        continue;
                    }
                    let e = expect(c);
                    let running = st.local_running(effs);
                    let exp = st.expected_on(&job.spec, LOCAL);
                    let basis = st.basis_on(&job.spec, q.place.sizing.as_ref(), LOCAL, q.evictions);
                    match self.local.admit_with(
                        b,
                        job,
                        eff,
                        &exp,
                        crate::runners::local::MachineNow {
                            running: &running,
                            last: st.last_local_start,
                            now,
                            force: local_forced,
                        },
                        Some(&basis),
                    ) {
                        Ok(g) => break Placed::Here(g, e),
                        Err(r) => {
                            // what this machine's admission waits for (a gap, room, a pressure) has no event: the
                            // machine is read on the sampler's beat while a job waits for it (the audit, C11)
                            local_waits = true;
                            dropped.push((LOCAL.into(), wait_text(&r)));
                            seen.insert(LOCAL.into(), r);
                            cands.retain(|c| !c.local);
                        }
                    }
                }
                Pick::Runner(n) => {
                    let c = cands.iter().find(|c| c.name == n).expect("the runner");
                    if let Some(why) = held(c) {
                        dropped.push((n.clone(), wait_text(&why)));
                        seen.insert(n.clone(), why);
                        cands.retain(|c| c.name != n);
                        continue;
                    }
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
        st.local_wait |= local_waits;
        // the head is placed: nothing is held for it any more
        if !matches!(placed, Placed::Wait(_))
            && st.reservation.as_ref().is_some_and(|r| r.job == job.id)
        {
            st.reservation = None;
        }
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
                st.last_local_start = forseti::LastStart {
                    at: Some(now),
                    small: forseti::admit::small(&st.expected_on(&job.spec, LOCAL)),
                };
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
            st.on.iter().any(|(k, o)| o.machine == *on && k != id)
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
        let rr = st
            .runners
            .get_mut(name)
            .expect("the runner, there before the placement");
        let grace_s = rr.grace();
        st.on.insert(
            id.clone(),
            OnMachine {
                machine: name.into(),
                since: now,
                expected_s,
                need_mib: job.spec.mem_mib.min,
                cores: job.spec.cores.min,
                priority: eff,
                restartable: job.spec.restartable,
                warm,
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
        // the route of its log, before the offer that leads to its start: no log comes before it
        st.refresh_routes(&id);
        if let Some(rr) = st.runners.get(name) {
            // a requeue of a job whose suite selects rows runs only the rows without a result
            let cpu_s = st.cpu_limit_on(&job.spec, name, rr.r.os);
            let spec = offer_spec(&job.spec, &q.place, st.rows.get(&id), cpu_s);
            // and the attempt keeps that box: a time out ends the job naming it
            st.attempts.boxed(&r, spec.timeout_s);
            rr.session.send(Frame::Offer {
                r: r.clone(),
                spec: Box::new(spec),
                priority: eff,
                input_key: q.input.clone().unwrap_or_default(),
                grant_hint: None,
                // the runner sizes the grant and its start gap from the job's history there
                expected: Some(st.expected_on(&job.spec, name)).filter(Expected::known),
                sizing: Some(Box::new(st.basis_on(
                    &job.spec,
                    q.place.sizing.as_ref(),
                    name,
                    q.evictions,
                ))),
            });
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
    cpu_s: Option<u64>,
) -> JobSpec {
    let mut out = attempt_spec(spec, place.suite.as_ref(), rows);
    out.derived.cpu_s = cpu_s;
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

/// The features a Linux runner offers a job of PROJECT: what its probe found, except `kvm` and `udmabuf`, plus the
/// opt-ins ENABLED for `(feature, PROJECT)` (D2): `sandbox` always, `udmabuf` and `render` when the probe found the
/// device or a GPU, only on a `mine` runner. `kvm` on a `mine` runner stays a probe fact for every project; on a
/// `my-cloud` or `shared` one it needs the hub's opt-in for PROJECT **and** the runner's own, which its probe lists as
/// `kvm-for:PROJECT` (its `runner.conf`).
pub(super) fn advertised(
    probed: &[String],
    enabled: &BTreeSet<(Feature, ProjectId)>,
    project: &ProjectId,
    trust: RunnerTrust,
) -> Vec<String> {
    let has = |d: &str| probed.iter().any(|x| x == d);
    let mut f: Vec<String> = probed
        .iter()
        .filter(|p| !matches!(p.as_str(), "kvm" | "udmabuf") && !p.starts_with("kvm-for:"))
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
        ] {
            if on(feature) && device.is_none_or(has) {
                f.push(feature.name().into());
            }
        }
    }
    f
}

/// What a job needs to start, as admission checks it (its minimum memory; its minimum cores, the hub knowing no CPU
/// history).
fn need_of(job: &Job) -> forseti::Need {
    let unknown = Expected {
        minutes: forseti::history::DEFAULT_MINUTES,
        cpu: f64::from(job.spec.cores.min),
        mem_p95_mib: None,
        io_p95_mbps: None,
    };
    forseti::Need::of(job, &unknown)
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

/// Runner NAME as backfill reads it at NOW: what the hub runs there; its budget comes from its `ready`.
fn runner_state(name: &str, now: u64, running: Vec<RunningJob>) -> forseti::MachineState {
    forseti::MachineState {
        name: name.into(),
        role: forseti::MachineRole::Dedicated,
        now,
        boot_id: String::new(),
        mem_total_mib: 0,
        mem_available_mib: 0,
        psi: forseti::Psi::default(),
        disk_free_gb: 0,
        disk_total_gb: 0,
        disk_unused_gib: 0,
        disk_health: Default::default(),
        on_ac: true,
        last_start: None,
        last_start_small: false,
        running,
        features: vec![],
        reachable: true,
        others: vec![],
        island: None,
    }
}

impl OnMachine {
    /// The job ID as a running job of its machine: it holds what it was granted, all in use (the hub can't see its
    /// memory), and gives it back at its expected end.
    fn running(&self, id: &str, held_mib: u64) -> RunningJob {
        RunningJob {
            id: JobId(id.into()),
            priority: self.priority,
            started: self.since,
            reserve_mib: held_mib,
            current_mib: held_mib,
            cores: self.cores,
            expected: Expected {
                minutes: self.expected_s / 60.0,
                cpu: f64::from(self.cores),
                mem_p95_mib: None,
                io_p95_mbps: None,
            },
            restartable: self.restartable,
            evicted_once: false,
            long_build: false,
        }
    }
}

/// A job the runner holds MIB for and the hub has no record of (the hub restarted): a running job of one core that
/// holds what the runner says, from NOW, for the default length.
fn unknown_held(id: &JobId, mib: u64, now: u64) -> RunningJob {
    RunningJob {
        id: id.clone(),
        priority: Priority::P3,
        started: now,
        reserve_mib: mib,
        current_mib: mib,
        cores: 1,
        expected: Expected {
            minutes: forseti::history::DEFAULT_MINUTES,
            cpu: 1.0,
            mem_p95_mib: None,
            io_p95_mbps: None,
        },
        restartable: false,
        evicted_once: false,
        long_build: false,
    }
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

/// A running job of the local runner's.
pub(super) fn running(
    id: &str,
    eff: Priority,
    now: u64,
    reserve_mib: u64,
    cores: u32,
) -> RunningJob {
    RunningJob {
        id: JobId(id.into()),
        priority: eff,
        started: now,
        reserve_mib,
        current_mib: 0,
        cores,
        expected: Expected {
            minutes: forseti::history::DEFAULT_MINUTES,
            cpu: f64::from(cores),
            mem_p95_mib: None,
            io_p95_mbps: None,
        },
        restartable: true,
        evicted_once: false,
        long_build: false,
    }
}
