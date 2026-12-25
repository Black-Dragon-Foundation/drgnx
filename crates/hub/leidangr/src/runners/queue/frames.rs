use super::*;

impl Queue {
    /// Runner NAME's health check at NOW: started when due (its probe asked, its canary offered, offered again after a
    /// refusal), judged once every answer is in or its wait has run out. A pass proves its bundle (the store's
    /// [`Health::Healthy`]), clears its strikes and returns it to rotation; a failure of a proven runner is a strike,
    /// which may bench it, and of an unproven one its [`Health::Failed`] (no strike: it was in no rotation).
    pub(super) fn health(&self, b: &saman::Blocking, st: &mut Core, name: &str, now: u64) {
        Self::drain_for_upgrade(st, name, now);
        // a paused runner takes no job and refuses every canary: no check, and the one that is due waits for the resume
        // (`Queue::set_paused_in` makes it due again)
        let jobs_off = self.paused_in(st, name);
        // the runner's own limits as the settings say now (`unknown-checks`, `strikes-to-bench`)
        let up = matches!(
            st.state_of(name),
            Some(
                RunnerState::Ready
                    | RunnerState::Benched(_)
                    | RunnerState::Unproven { .. }
                    | RunnerState::Unanswered { .. }
            )
        );
        let Some(r) = st.runners.get_mut(name) else {
            return;
        };
        if r.check.is_none() && up && !jobs_off && r.next_check != 0 && now >= r.next_check {
            r.session.send(Frame::Probe);
            r.check_when_calm = false;
            r.check = Some(Check {
                started: now,
                canary: None,
                last_offer: 0,
                refused: None,
                facts: Facts::default(),
            });
        }
        let on_battery = r.ready.as_ref().map(|n| n.on_battery);
        let state_version = r.version;
        let Some(c) = r.check.as_mut() else {
            return;
        };
        c.facts.skew = r.skew;
        let offer = !jobs_off && c.may_offer(on_battery, state_version, now);
        // a check parked for the runner's own state has no time limit: its event ends it ([`Facts::parked`])
        let done =
            c.facts.complete() || (!c.facts.parked() && now >= c.started + health::CHECK_WAIT_S);
        if offer && !done {
            let nonce = nonce(b);
            let id = canary_id(name, now, &nonce);
            c.canary = Some(id.clone());
            c.last_offer = now;
            let r = JobRef {
                job: id.clone(),
                attempt: 1,
                nonce,
            };
            let mut spec = blank_spec("health check");
            spec.kind = forseti::Kind::Canary;
            spec.command = vec!["true".into()];
            spec.tree = PathBuf::from("/src/health");
            spec.cwd = PathBuf::from(".");
            spec.mem_mib = Range { min: 64, max: 256 };
            spec.timeout_s = 60;
            spec.restartable = false;
            // the canary is a job of the store (kind canary, offered to this runner): its end, its stop and a restart
            // are the store's transitions, as any job's
            let canary_job = id.clone();
            let canary = new_job(
                b,
                &Submit {
                    id: id.clone(),
                    session: None,
                    own: Priority::P1,
                    spec: spec.clone(),
                    place: Placement::default(),
                    pending: None,
                    inputs: None,
                },
                now,
            );
            let ctx = st.ctx_for(now, &id);
            match st.store.canary(canary, name, &ctx) {
                Ok(fx) => self.carry(b, st, fx, Some(&id), now, &mut vec![]),
                Err(e) => tracing::warn!("runners: {name}: its canary {id}: {}", e.message()),
            }
            st.attempts.step(
                now,
                AEvent::Placed {
                    job: id.clone(),
                    attempt: 1,
                    nonce: r.nonce,
                    runner: name.into(),
                    grace_s: 0,
                    restartable: false,
                },
            );
            st.refresh_routes(&id);
            if let Some(rr) = st.runners.get(name) {
                rr.session.send(Frame::Job {
                    r,
                    spec: Box::new(spec),
                    priority: Priority::P1,
                    input_key: String::new(),
                    expected: None,
                    est: Default::default(),
                    head: None,
                });
            }
            Self::started_ack(st, &canary_job, &jb::Site::Runner(name.into()));
            return;
        }
        if !done {
            return;
        }
        let Some(c) = r.check.take() else {
            return;
        };
        let proven = matches!(st.store.fitness(name).health(), Health::Healthy { .. });
        let judged = health::judge(&c.facts);
        // a command that waits for this runner's check (`ratatoskr update`) waits on this event, never on a clock
        let (verdict, reason) = match &judged {
            Judged::Pass => ("pass", String::new()),
            Judged::Unknown(why) => ("unknown", why.clone()),
            Judged::Fail(why) => ("fail", why.clone()),
        };
        self.keys.tell_event(
            "runners/health-ended",
            serde_json::json!({"name": name, "verdict": verdict, "reason": reason}),
        );
        // a pass leaves no check due; anything else is tried again after `RETRY_S` (see there for why a timer), or, when a
        // pressure over the runner's target hid the answer, once the runner says it is under it (it may have said so
        // already)
        let hidden = matches!(judged, Judged::Unknown(_)) && c.facts.pressed;
        let over = r.ready.as_ref().is_some_and(|n| n.state.over_target());
        r.check_when_calm = hidden && over;
        r.next_check = match judged {
            Judged::Pass => 0,
            _ if hidden && !over => now,
            _ => now + health::RETRY_S,
        };
        match &judged {
            Judged::Pass => {
                tracing::info!("runners: {name}: the health check passed");
                if let Some(note) = health::clock_note(&c.facts) {
                    tracing::info!("runners: {name}: {note}");
                }
            }
            Judged::Unknown(why) => {
                tracing::info!("runners: {name}: its health check could not tell: {why}")
            }
            Judged::Fail(why) if !proven => {
                tracing::info!("runners: {name}: its first health check failed: {why}")
            }
            Judged::Fail(why) => tracing::info!("runners: {name}: the health check failed: {why}"),
        }
        // the one writer of its health, strikes and bench ([`fitness::step`]): a pass clears them; no answer is no fact
        // (no strike, never a bench; `unknown-checks` of them in a row hold it); a proven bundle's failure is a strike
        st.fitness_event(name, &FitEvent::Check(&judged), now);
        if let Some(job) = c.canary {
            // a canary the check gave up waiting for ends cancelled (a no-op when it ended with its verdict)
            self.canary_event(
                b,
                st,
                &job,
                jb::Event::verdict(forseti::Verdict::Cancelled),
                now,
            );
            st.attempts.forget(&job);
            st.refresh_routes(&job);
        }
    }

    /// Runner NAME's upgrade drain at NOW ([`Queue::upgrade_drain`]): the upgrade told once its attempts (a canary's
    /// aside) have ended, or, past [`forseti::drain::DRAIN_ABANDON_S`] from the drain's first tick, which still run (the
    /// drain then ends). An upgrade that stopped waiting ends the drain.
    fn drain_for_upgrade(st: &mut Core, name: &str, now: u64) {
        // a runner whose user lingers keeps its attempts in their units through the swap, and the new `serve` takes them
        // back at its `hello` (one owner: the serve's lock): there is nothing to wait for. Without linger the attempts
        // end with the link, so the swap waits for them.
        let lingers = st.runners.get(name).is_some_and(|r| r.linger);
        let open: Vec<String> = st
            .attempts
            .attempts()
            .filter(|((job, _), a)| {
                !lingers && a.runner == name && a.state.open() && !is_canary(job)
            })
            .map(|((job, n), _)| format!("{job}.{n}"))
            .collect();
        let Some(r) = st.runners.get_mut(name) else {
            return;
        };
        let Some(d) = r.upgrade.as_mut() else {
            return;
        };
        let Some(tx) = d.told.take() else {
            // told already: drained, it waits for the swap's end
            return;
        };
        if tx.is_closed() {
            tracing::info!("runners: {name}: the upgrade stopped; it takes jobs again");
            r.upgrade = None;
            return;
        }
        let since = *d.since.get_or_insert(now);
        if open.is_empty() {
            annall::done(tx.send(Ok(())).map_err(|_| "gone"), "upgrade");
        } else if now >= since + forseti::drain::DRAIN_ABANDON_S {
            annall::done(tx.send(Err(open)).map_err(|_| "gone"), "upgrade");
            r.upgrade = None;
        } else {
            d.told = Some(tx);
        }
    }

    /// Canary JOB's EVENT in the store, its effects carried (its end is told to no job layer: a canary is no job of it).
    fn canary_event(&self, b: &saman::Blocking, st: &mut Core, job: &str, ev: jb::Event, now: u64) {
        let fx = st.apply(job, ev, now);
        self.carry(b, st, fx, Some(job), now, &mut vec![]);
    }

    /// The canary of a check on RUNNER ended: VERDICT, or none when it never ran (refused for WHY: offered again on the
    /// event the reason waits for, by [`Check::may_offer`], and at no other time).
    fn canary_ended(
        st: &mut Core,
        job: &str,
        verdict: Option<forseti::Verdict>,
        why: Option<WaitReason>,
        text: &str,
    ) {
        for r in st.runners.values_mut() {
            let on_battery = r.ready.as_ref().map(|n| n.on_battery);
            let version = r.version;
            let over = r.ready.as_ref().is_some_and(|n| n.state.over_target());
            if let Some(c) = r.check.as_mut()
                && c.canary.as_deref() == Some(job)
            {
                match verdict {
                    Some(v) => {
                        c.facts.pressed = over && v == forseti::Verdict::Timeout;
                        c.facts.canary = Some(v);
                        c.facts.turned_down = None;
                        c.facts.refused = None;
                    }
                    None => {
                        c.canary = None;
                        let battery = matches!(why, Some(WaitReason::OnBattery));
                        if let Some(why) = &why {
                            let words = turned_down_words(why);
                            let next = if battery {
                                "the next waits for the battery to change"
                            } else {
                                "the next is offered at the runner's next state"
                            };
                            tracing::info!(
                                "runners: a health check's canary was turned down: {words}; {next}"
                            );
                            c.facts.turned_down = Some(words);
                        } else {
                            // no typed reason: the runner's own words are the failure (a bundle that lacks a helper, a
                            // register it cannot read), and the hub log has them
                            tracing::warn!("runners: a health check's canary was refused: {text}");
                            c.facts.refused = Some(text.to_string());
                        }
                        c.refused = Some(Refused {
                            on_battery,
                            // a refusal in text (a failure of the runner) is offered again as before: no
                            // state of the runner's load changes it
                            state_version: (why.is_some() && !battery).then_some(version),
                        });
                    }
                }
                return;
            }
        }
    }

    /// The strike a verdict of RUNNER's is, if any: counted, and the runner benched at its second.
    /// A strike is an event of the runner's health: a check is due, which proves it still works or confirms the bench.
    pub(super) fn strike_of(st: &mut Core, runner: &str, v: &forseti::Verdict, now: u64) {
        let Some(r) = st.runners.get(runner) else {
            return;
        };
        let link_up = !matches!(r.link.link(), fitness::Link::Down { .. });
        st.fitness_event(runner, &FitEvent::Verdict { v, link_up }, now);
    }

    /// RUNNER's health check is due at NOW unless one is: an event of the runner's health, never a wait on a clock.
    pub(super) fn check_due(st: &mut Core, runner: &str, now: u64) {
        if let Some(r) = st.runners.get_mut(runner)
            && r.next_check == 0
        {
            r.next_check = now.max(1);
        }
    }

    /// The link event EV of [`Msg::Link`] over ST at NOW: what it ended is the outcomes.
    pub(super) fn link_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        ev: LinkEvent,
        now: u64,
    ) -> Vec<Outcome> {
        let mut out = vec![];
        // any event of a link is the runner heard (a `Lost` or `Bye` too: it was heard until then)
        let heard = match &ev {
            LinkEvent::Frame { runner, .. }
            | LinkEvent::Logged { runner, .. }
            | LinkEvent::LogGap { runner, .. }
            | LinkEvent::Clock { runner, .. }
            | LinkEvent::Lost { runner, .. }
            | LinkEvent::Bye { runner } => runner,
        };
        if let Some(r) = st.runners.get_mut(heard) {
            r.heard_at = Some(now);
        }
        match ev {
            LinkEvent::Logged { runner, r, upto } => {
                st.attempts.logged(&r, upto);
                st.attempts.heard_from(&r, now);
                // the log grew: a sign of life, at the hub's own time
                if st.attempts.frame_ok(&runner, &r) == Some(false) {
                    st.live.touch(&r.job, now, super::live::Fact::Log);
                }
            }
            // the hub's copy ends before the chunk began: attach again there, so the runner sends what the copy lacks
            LinkEvent::LogGap {
                runner,
                r,
                copy_len,
            } => {
                st.attempts.logged(&r, copy_len);
                if st.attempts.frame_ok(&runner, &r) == Some(false) {
                    let ask = vec![Effect::ResumeLog {
                        job: r.job.clone(),
                        attempt: r.attempt,
                        offset: copy_len,
                    }];
                    self.apply(b, st, ask, now, &mut out);
                }
            }
            // read where the pong was received (the session), never against this event's handling
            LinkEvent::Clock {
                runner,
                skew,
                slow,
                watch,
            } => {
                if let Some(r) = st.runners.get_mut(&runner) {
                    r.skew = Some(skew);
                    // the runner has no file watches: said once when it begins (it falls back to a look every tick),
                    // and shown in the list for as long as it lasts
                    if watch.is_some() && r.watch != watch {
                        tracing::warn!(
                            "runners: {runner}: file watches unavailable: {}",
                            watch.as_deref().unwrap_or_default()
                        );
                    }
                    r.watch = watch;
                    if let Some(s) = health::past_bound(slow.as_ref())
                        && let Some(line) = health::slow_warning(&runner, s, &mut r.slow_told)
                    {
                        tracing::warn!("{line}");
                    }
                    r.slow = slow;
                }
            }
            LinkEvent::Lost { runner, why } => {
                tracing::info!("runners: {runner}: the link is lost ({why})");
                self.link_lost(b, st, &runner, now, &mut out);
            }
            LinkEvent::Bye { runner } => self.link_lost(b, st, &runner, now, &mut out),
            LinkEvent::Frame {
                runner,
                link,
                frame,
            } => {
                // an artifact's frame is the copies' ([`Queue::artifact_frame`]); the rest are the jobs' and the runner's
                let committed = matches!(frame, Frame::Committed { .. });
                if let Some(f) = self.artifact_frame(b, st, &runner, link, frame, now) {
                    self.frame(b, st, &runner, f, now, &mut out);
                } else if committed {
                    // the artifact is on that runner now: the jobs held there for their inputs are looked at at once
                    self.review_held_on(b, st, Some(&runner), now, &mut out);
                }
            }
        }
        out
    }

    /// Returns once runner NAME's new link has settled (its `hello-ok` came, or the link ended), or after WITHIN
    /// ([`HELLO_SETTLE`] for `connect`): a new link is `unreachable` (since 0) from its dial until its `hello-ok`
    /// ([`Queue::set_session`]).
    pub async fn settled(&self, name: &str, within: Duration) {
        let settle = async {
            loop {
                let heard = self.heard.notified();
                let mut heard = std::pin::pin!(heard);
                // registered before the look, so an event between the two is not missed
                heard.as_mut().enable();
                let name = name.to_string();
                // a look at the state, which runs at once: a link settles before the restore has run
                let waiting = self
                    .setup_ask(move |_, _, st| {
                        st.runners.get(&name).is_some_and(|r| {
                            r.link.link() == fitness::Link::Down { since: 0 } && !r.session.ended()
                        })
                    })
                    .await;
                // an owner that ended settles nothing more
                if !waiting.unwrap_or(false) {
                    return;
                }
                heard.await;
            }
        };
        match crate::clock::timeout(within, settle).await {
            Ok(()) => {}
            // the runner's state is the owner's; we only stopped waiting for it to settle
            Err(stund::Elapsed) => {
                let who = name.to_string();
                let step = self
                    .setup_ask(move |_, _, st| {
                        let r = st.runners.get(&who)?;
                        r.link.start_step().map(String::from)
                    })
                    .await;
                let step = step
                    .ok()
                    .flatten()
                    .map_or(String::new(), |s| format!(" (its serve starts: {s})"));
                tracing::info!(
                    "runners: {name}: no hello-ok within {within:?}{step}; stopped waiting"
                );
            }
        }
    }

    /// Returns once every Mac runner whose link lives has answered its first probe, or after WITHIN. A check's plan
    /// reads the Macs' one identity: read before those answers (a hub that just started) it would be none, the stage
    /// would be another job than the one the same tree made before, and no check would join it or reuse its pass.
    pub async fn macs_answered(&self, within: Duration) {
        let answered = async {
            loop {
                let heard = self.heard.notified();
                let mut heard = std::pin::pin!(heard);
                // registered before the look, so an event between the two is not missed
                heard.as_mut().enable();
                let waiting = self
                    .setup_ask(move |_, _, st| {
                        st.runners.values().any(|r| {
                            let coming = matches!(
                                r.link.link(),
                                fitness::Link::Up | fitness::Link::Down { since: 0 }
                            );
                            r.r.os == Os::Macos && !r.probed && coming
                        })
                    })
                    .await;
                if !waiting.unwrap_or(false) {
                    return;
                }
                heard.await;
            }
        };
        match crate::clock::timeout(within, answered).await {
            Ok(()) => {}
            // the check goes on without the Macs' identity: at worst it does work again, it never takes a wrong pass
            Err(stund::Elapsed) => {
                let silent = self
                    .setup_ask(|_, _, st| {
                        let silent = st
                            .runners
                            .iter()
                            .filter(|(_, r)| r.r.os == Os::Macos && !r.probed);
                        silent.map(|(n, _)| n.clone()).collect::<Vec<_>>()
                    })
                    .await
                    .unwrap_or_default();
                tracing::info!(
                    "runners: no probe answer within {within:?} from {}; stopped waiting",
                    silent.join(", ")
                );
            }
        }
    }

    /// Returns once runner NAME's probe is in (its features are known): what a test waits for to put the probe before
    /// a start, deterministically. Woken by each link event, never by a clock.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn probed(&self, name: &str) {
        loop {
            let heard = self.heard.notified();
            let mut heard = std::pin::pin!(heard);
            // registered before the look, so an event between the two is not missed
            heard.as_mut().enable();
            let name = name.to_string();
            let probed = self
                .setup_ask(move |_, _, st| st.runners.get(&name).is_some_and(|r| r.probed))
                .await;
            if probed.unwrap_or(true) {
                return;
            }
            heard.await;
        }
    }

    /// Runner NAME's link is new or lost: every job it refused is given to it again.
    fn holds_end(st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            r.busy_held.clear();
        }
    }

    /// What runner NAME holds that its refusals named may have changed (an attempt finished there, or it fills again): the
    /// jobs it refused for its busy threads, slot family, island, output folders or admission are given to it again. A job
    /// that waits for a named folder is not: the folder is no freer for either event, and each offer of the job costs a
    /// checkout ([`Queue::outputs_may_end`]).
    fn busy_may_end(st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            Self::keep_named(&mut r.busy_held);
        }
    }

    /// Of HELD only the jobs that wait for a named folder stay.
    fn keep_named(held: &mut BTreeMap<String, WaitReason>) {
        held.retain(
            |_, why| matches!(why, WaitReason::MergeWaiting { folders, .. } if !folders.is_empty()),
        );
    }

    /// Runner NAME said a state that lets more in (more free memory or disk, the stop over), with FREE_MIB free for jobs
    /// and its DISK: only the refusals that depend on the room may end, and each only when the new state covers it: no
    /// room for the memory when FREE_MIB covers its need, the disk need when the disk covers it with its reserve above
    /// the stop floor, the stop floor when the disk is back at it. A rise that stays below a held job's need keeps it
    /// held (the NoRoom loop, 2026-12-20: every jitter of free memory gave back jobs that need far more, each refused
    /// again about once a second). Every other refusal ends with its own event (a finish there, a core more free, a new
    /// link, and a disk report for the disk's state, [`Queue::disk_may_end`]): a memory rise says nothing of them.
    fn room_may_end(
        st: &mut Core,
        name: &str,
        free_mib: i64,
        disk: Option<forseti::attempt::DiskRoom>,
    ) {
        if let Some(r) = st.runners.get_mut(name) {
            r.busy_held.retain(|_, why| match why {
                WaitReason::NoRoom { need_mib, .. } => {
                    free_mib < i64::try_from(*need_mib).unwrap_or(i64::MAX)
                }
                WaitReason::DiskNeed {
                    need_mib,
                    reserved_mib,
                    ..
                } => disk.is_none_or(|d| {
                    forseti::disk::hold::disk_hold(d.free_mib, *need_mib, *reserved_mib, d.stop_mib)
                        .is_some()
                }),
                WaitReason::DiskFloorStop { .. } => disk.is_none_or(|d| d.free_mib < d.stop_mib),
                _ => true,
            });
        }
    }

    /// Runner NAME's disk report REP: the refusals for its disk's state end when the report says it is over: a read-only
    /// filesystem that is writable now, a btrfs with 4 GiB or more unallocated (or no btrfs).
    fn disk_may_end(st: &mut Core, name: &str, rep: &forseti::disk::DiskReport) {
        let writable = !rep.fs.iter().any(|f| f.read_only);
        let allocated = rep
            .btrfs_unallocated
            .is_none_or(|u| u >= 4 * forseti::disk::GIB);
        if let Some(r) = st.runners.get_mut(name) {
            r.busy_held.retain(|_, why| match why {
                WaitReason::DiskReadOnly => !writable,
                WaitReason::DiskAlloc => !allocated,
                _ => true,
            });
        }
    }

    /// Runner NAME says that its pool folders FREE can be used (`outputs-free`): the jobs whose
    /// [`WaitReason::MergeWaiting`] names one of them are given to it again, and no other job. A FREE with no folder says
    /// that the event of an [`WaitReason::OutputBusy`] (an attempt's end) came before its refusal: it ends each of them.
    fn outputs_may_end(st: &mut Core, name: &str, free: &[String]) {
        if let Some(r) = st.runners.get_mut(name) {
            r.busy_held.retain(|_, why| match why {
                WaitReason::MergeWaiting { folders, .. } => {
                    !folders.is_empty() && !folders.iter().any(|f| free.contains(f))
                }
                WaitReason::OutputBusy { .. } => !free.is_empty(),
                _ => true,
            });
        }
    }

    /// The demand for runner NAME's pool folders (the settle scheduler's facts, docs/develop/sleipnir.md "The settle
    /// scheduler"): per folder that its `MergeWaiting` holds name, the highest effective priority of the queued jobs that
    /// wait for it, the most dependents of one of them and how many wait. Read from `busy_held`, the holds' one store.
    pub(super) fn demand_of(st: &Core, name: &str) -> Vec<forseti::settle::Demand> {
        let Some(r) = st.runners.get(name) else {
            return vec![];
        };
        let waits: Vec<(&String, &Vec<String>)> = r
            .busy_held
            .iter()
            .filter_map(|(job, why)| match why {
                WaitReason::MergeWaiting { folders, .. } if !folders.is_empty() => {
                    Some((job, folders))
                }
                _ => None,
            })
            .collect();
        if waits.is_empty() {
            return vec![];
        }
        // the priorities the jobs have now, as the placement lifts them (a job that others wait for takes theirs)
        let all: Vec<Job> = st
            .store
            .live_arcs()
            .iter()
            .map(|j| Self::forseti_job(j))
            .collect();
        let eff = Self::effective_in(st, &all);
        let mut by: BTreeMap<String, forseti::settle::Demand> = BTreeMap::new();
        for (job, folders) in waits {
            let Some(q) = st.job(job) else { continue };
            let priority = eff.get(&JobId(job.clone())).copied().unwrap_or(q.own);
            for f in folders {
                let d = by
                    .entry(f.clone())
                    .or_insert_with(|| forseti::settle::Demand {
                        folder: f.clone(),
                        priority,
                        dependents: 0,
                        waiting: 0,
                    });
                if (priority as u8) < (d.priority as u8) {
                    d.priority = priority;
                }
                d.dependents = d.dependents.max(q.spec.derived.dependents);
                d.waiting += 1;
            }
        }
        by.into_values().collect()
    }

    /// Runner NAME answered another job (it admitted one, or refused one): the jobs it refused because its admission had
    /// no place for the job ([`WaitReason::Busy`]) are given to it again; the other busy refusals stay.
    fn busy_answered(st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            r.busy_held.retain(|_, why| *why != WaitReason::Busy);
        }
    }

    /// Runner NAME's link is new or lost: its pull and what it was told (a waiting job, the head) belonged to that link. A
    /// new link's `serve` pulls again at its first state, and hears `job-waiting` and the head again at the next pass.
    fn link_ended(st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            r.pull = None;
            r.waiting_told = None;
            r.head_told = None;
            r.demand_told = None;
            r.prio_told.clear();
            // the settle view was that link's: `jobs why` never says a decision of a dead link
            r.settle.clear();
        }
    }

    /// Runner NAME's state changed (a new link, its battery, its switches): what it refused for a reason that does not end
    /// by itself ([`Class::Never`]) is given to it again.
    pub(super) fn never_may_end(st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            r.never_held.clear();
        }
    }

    /// Canary JOB of a health check that was dropped (its link lost or replaced) never ran to a verdict, and ends so (a
    /// no-op when the loss ended it already); the check is gone, so its end is no verdict on the runner.
    pub(super) fn dropped_canary(&self, b: &saman::Blocking, st: &mut Core, job: &str, now: u64) {
        self.canary_event(
            b,
            st,
            job,
            jb::Event::verdict(forseti::Verdict::Cancelled),
            now,
        );
        st.attempts.forget(job);
        st.refresh_routes(job);
    }

    fn link_lost(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        st.telemetry.lost(runner);
        Self::holds_end(st, runner);
        Self::never_may_end(st, runner);
        Self::link_ended(st, runner);
        // a copy from it ends; one to it waits for its next link
        self.relays_lost(b, st, runner, now);
        // a health check the loss cut short is no verdict on the runner: its canary's attempt is no job that ran
        let canary = st
            .runners
            .get(runner)
            .and_then(|r| r.check.as_ref())
            .and_then(|c| c.canary.clone());
        // a link lost while jobs ran is a strike the second time in a day
        let ran = st.attempts.attempts().any(|((job, _), a)| {
            a.runner == runner && a.state.open() && Some(job) != canary.as_ref()
        });
        if let Some(r) = st.runners.get_mut(runner) {
            // the check is dropped, never judged, and a fresh one is due on the next link (its canary's end, when
            // the loss ends it, finds no check and is ignored)
            if r.check.take().is_some() {
                r.next_check = now;
                tracing::info!(
                    "runners: {runner}: the link was lost during the health check; it runs again"
                );
            }
            // a Mac on battery that goes quiet is asleep (its lid closed): no strike, its attempts keep their grace
            let asleep = r.r.os == Os::Macos && r.ready.as_ref().is_some_and(|n| n.on_battery);
            // a loss in the hub's own restart of its `serve` (an upgrade, the update's bundle copy, a changed flag) is
            // planned: no strike, and no loss of the day
            let planned = r.restarting;
            if ran && planned {
                tracing::info!(
                    "runners: {runner}: the link was lost in a planned restart; no strike"
                );
            }
            // a link that ended before its `hello-ok` was no link the jobs ran on: the outage was counted when the last
            // one was lost, and a dial that fails in it is no second loss
            let ran = ran && r.link.up();
            // a login the user must do stays the reason until the runner's next hello
            r.link.lost(asleep, now);
            st.fitness_event(
                runner,
                &FitEvent::LinkLost {
                    ran,
                    planned,
                    asleep,
                },
                now,
            );
        }
        let effects = st.attempts.step(
            now,
            AEvent::LinkLost {
                runner: runner.into(),
            },
        );
        let jobs = jobs_of(&effects);
        self.apply(b, st, effects, now, out);
        if let Some(job) = canary {
            self.dropped_canary(b, st, &job, now);
        }
        self.sync_runner(b, st, runner, &BTreeMap::new(), now, out);
        let on: BTreeSet<String> = st
            .attempts
            .attempts()
            .filter(|(_, a)| a.runner == runner)
            .map(|((j, _), _)| j.clone())
            .chain(jobs)
            .collect();
        for j in on {
            Self::put_attempts(st, &j);
        }
    }

    fn frame(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        f: Frame,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        self.watch.frame(runner, &f, now);
        // the attempts a hello's list says the runner holds frozen: the one source of that fact after a loss
        let mut reported: BTreeMap<String, jb::Reported> = BTreeMap::new();
        let ev = match f {
            Frame::HelloOk {
                version,
                attempts,
                linger,
                ceiling_mib,
                ..
            } => {
                Self::holds_end(st, runner);
                Self::never_may_end(st, runner);
                // a new link: the runner's state, its pull and what it was told are the old link's
                Self::link_ended(st, runner);
                if let Some(r) = st.runners.get_mut(runner) {
                    // up: a benched runner stays out of rotation until a check passes or the user unbenches it, an
                    // unproven one until its check passes (its fitness, read at each look). A new link is an event of
                    // the runner's health: its check is due at once, on every link
                    r.link.hello(version, PROTO_VERSION);
                    r.next_check = 1;
                    // another runner protocol: no job, no health check (its frames are not ours to read), until
                    // `runner upgrade` gives it a bundle of ours and the next link says hello again
                    if version != PROTO_VERSION {
                        r.next_check = u64::MAX;
                    }
                    // linger is read again at every hello: without it the jobs there end with the login, so their
                    // attempts have no grace, from now on and for those placed before
                    r.linger = linger;
                    // the machine's ceiling is the runner's word, read again at every hello
                    r.ceiling_mib = (ceiling_mib > 0).then_some(ceiling_mib);
                    // what it holds is known from this link's inventory on: its copies are sources again
                    r.hello_link = r.session.id();
                    let grace = r.grace();
                    st.attempts.set_grace(runner, grace);
                }
                // a copy to it asks again what it has
                self.relays_relinked(b, st, runner, now);
                // and hears what to keep on its disk
                Self::send_pins(st, runner);
                // and what the hub holds there: a running attempt it does not name is the runner's to hold and end, never
                // the hub's to cancel (the hub may only have lost its record)
                let held = st.attempts.named(runner);
                if let Some(r) = st.runners.get(runner) {
                    r.session.send(Frame::Named { attempts: held });
                }
                // it follows the user's live switches (its battery pause; this machine's laptop-only mode)
                self.send_rules(st, runner);
                reported = attempts
                    .iter()
                    .filter_map(|a| Some((a.r.job.clone(), reported_of(a.frozen.as_ref()?))))
                    .collect();
                AEvent::Hello {
                    runner: runner.into(),
                    listed: attempts.iter().map(Listed::from).collect(),
                }
            }
            Frame::Admit { r, grant } => {
                Self::busy_answered(st, runner);
                if st.attempts.frame_ok(runner, &r) == Some(false) {
                    // backfill counts what the runner holds for it (its room), read when it is needed
                    if let Some(o) = st.on.get_mut(&r.job) {
                        o.cores = grant.cores;
                    }
                    // a job with frozen inputs syncs them first; its start follows the last `sync-need`
                    let frozen = (!is_canary(&r.job)).then(|| st.frozen_of(&r.job)).flatten();
                    match frozen {
                        Some(f) => Self::sync_have(b, st, runner, &r, &f),
                        None => self.start(b, st, runner, &r),
                    }
                }
                AEvent::FrameFrom {
                    runner: runner.into(),
                    r,
                }
            }
            Frame::Refuse { r, why, reason } => {
                let current = st.attempts.frame_ok(runner, &r) == Some(false);
                let job = r.job.clone();
                // the runner started this job and found a check that no pull can know (its threads, slot family, island or
                // an output folder are in use, its lock or its disk say no, or its admission had no place for the job):
                // nothing is given to it for this job until an attempt finishes there, a newer state that has more room,
                // a core more free, or (a full admission) another answer: no state frame follows these refusals, and a
                // job again at once is a loop at the speed of the link (the concurrency audit, C3; proof run ipf12: one job
                // many times a second, each refused, "waited 0 s"). The refusals that never end by themselves or end with
                // the machine's own state have a hold of their own, below
                if let Some(held) = &reason
                    && !state_refusal(held)
                    && current
                    && !is_canary(&job)
                    && let Some(state) = st.state_of(runner)
                    && !matches!(class_of(held, runner, Some(&state)), Class::Never)
                    && let Some(rr) = st.runners.get_mut(runner)
                {
                    rr.busy_held.insert(job.clone(), held.clone());
                }
                // a refusal that does not end by itself (its light-only mode, a mode, an OS) or ends with the machine's own
                // state (its battery: proof run ipf5 had 9029 offers in 3.5 minutes): this job is offered to that
                // runner no more until its state changes, and `jobs why` says why
                if let Some(why) = &reason
                    && current
                    && !is_canary(&job)
                    && let Some(state) = st.state_of(runner)
                    && (matches!(class_of(why, runner, Some(&state)), Class::Never)
                        || state_refusal(why))
                    && let Some(rr) = st.runners.get_mut(runner)
                {
                    rr.never_held.insert(job.clone(), why.clone());
                }
                // a refusal that names a wait (room, a disk pass, a settle) came before any admission: the offer
                // was no start, and takes no attempt number
                let waited = reason.as_ref().map(wait_name);
                let effects = st.attempts.step(
                    now,
                    AEvent::Refused {
                        runner: runner.into(),
                        r,
                        waited: waited.clone(),
                    },
                );
                if current && !is_canary(&job) {
                    // the reason's name is in the line, so a loop of refusals shows which one it is
                    tracing::info!(
                        "runners: {runner} refused job {job} ({}): {why}",
                        waited.as_deref().unwrap_or("no wait")
                    );
                }
                self.apply(b, st, effects, now, out);
                Self::put_attempts(st, &job);
                if is_canary(&job) {
                    // a check's canary refused (the runner busy): offered again
                    st.attempts.forget(&job);
                    st.refresh_routes(&job);
                    Self::canary_ended(st, &job, None, reason, &why);
                }
                return;
            }
            // how far the current attempt's tests are, and that it used CPU: live facts, never a job's state
            // the runner's controller told its state (the allocator design, 5.3.9): a hint, sent on change only, taken when
            // its version is newer than the last (an older one, from before a hello or a restart, changes nothing). The hub
            // gives no job from it, and takes no permanent decision from it: a job goes only to a runner that pulls. A state
            // that is not `fill` ends the standing pull (the runner pulls again when it fills); a state that lets more in
            // may make a refused job givable again.
            Frame::State {
                version,
                mut frame,
                slots,
                images,
                on_battery,
                disk,
                ..
            } => {
                let Some(rr) = st.runners.get(runner) else {
                    return;
                };
                if rr.ready.is_some() && rr.version >= version {
                    return;
                }
                // a runner in `fill`, one that drains with a backfill window and one whose hold lets light jobs in keep
                // their pull (one rule, `takes_pulls`)
                let filling = frame.takes_pulls();
                let fills = |s: &forseti::control::StateFrame| {
                    matches!(s.state, forseti::control::State::Fill)
                };
                let (more, opens, battery_moved) = match rr.ready.as_ref() {
                    None => (true, filling, false),
                    Some(was) => {
                        // it takes jobs again, or it takes all jobs again after it took some only
                        let opens = (filling && !was.state.takes_pulls())
                            || (fills(&frame) && !fills(&was.state));
                        (
                            frame.free_for_jobs_mib > was.state.free_for_jobs_mib
                                || opens
                                || disk.map(|d| d.free_mib) > was.disk.map(|d| d.free_mib),
                            opens,
                            was.on_battery != on_battery,
                        )
                    }
                };
                if battery_moved {
                    Self::never_may_end(st, runner);
                }
                let free_now = frame.free_for_jobs_mib;
                if let Some(r) = st.runners.get_mut(runner) {
                    r.version = version;
                    if r.check_when_calm && !frame.over_target() {
                        r.check_when_calm = false;
                        r.next_check = now;
                    }
                    if !filling {
                        r.pull = None;
                    } else if opens {
                        // a runner that fills again may take what it refused for threads or other busy reasons
                        Self::keep_named(&mut r.busy_held);
                    }
                    // one ceiling (audit D8): the floor test's and the room test's read the same value. A state with no
                    // figure (0) says nothing of the ceiling: the hello's or the last `ceiling` frame's word stays, and
                    // the state's copy takes it
                    match frame.ceiling_mib {
                        0 => frame.ceiling_mib = r.ceiling_mib.unwrap_or(0),
                        c => r.ceiling_mib = Some(c),
                    }
                    r.ready = Some(ReadyNow {
                        // a state frame has no read time: the hub's arrival time stands for it
                        sampled_ms: Some(now.saturating_mul(1000)),
                        available_mib: frame.terms.avail_mib,
                        slots,
                        images,
                        on_battery,
                        ours_mib: frame.need_mib,
                        others_mib: 0,
                        state: frame,
                        disk,
                    });
                }
                if more {
                    Self::room_may_end(st, runner, free_now, disk);
                }
                return;
            }
            // the runner's controller is in `fill` and asks for a job: it stands until a job answers it (a pull of an older
            // state than the last one taken is not taken). The queue places again: the first job of its order that fits
            // goes to this runner.
            Frame::Pull {
                version,
                free_for_jobs_mib,
            } => {
                if let Some(r) = st.runners.get_mut(runner)
                    && r.version <= version
                {
                    r.pull = Some(free_for_jobs_mib);
                }
                return;
            }
            Frame::Tests { r, progress } => {
                st.attempts.heard_from(&r, now);
                if st.attempts.frame_ok(runner, &r) == Some(false) {
                    self.tests_feed
                        .changed(&r.job, &super::live::progress_wire(&progress));
                    st.live.set_tests(&r.job, progress, now);
                }
                return;
            }
            Frame::Active { r, cpu } => {
                st.attempts.heard_from(&r, now);
                if cpu && st.attempts.frame_ok(runner, &r) == Some(false) {
                    st.live.touch(&r.job, now, super::live::Fact::Cpu);
                }
                return;
            }
            Frame::SyncNeed {
                r,
                blobs,
                commit,
                refs,
            } => {
                if st.attempts.frame_ok(runner, &r) == Some(false) {
                    let ask = SyncAsk {
                        blobs: &blobs,
                        commit,
                        refs: &refs,
                    };
                    self.sync_need(b, st, runner, &r, ask, now);
                }
                return;
            }
            // the runner's host said its network changed (its kernel announced it): the facts `runner net` shows are
            // these now; the hub does nothing else (a link that the change cut ends by itself and is dialled again)
            Frame::NetChanged { net } => {
                if let Some(r) = st.runners.get_mut(runner) {
                    r.net = net;
                }
                return;
            }
            Frame::ProbeResult {
                facts,
                missing,
                limits,
                features,
                // the runner's readies carry it too, every 2 s
                mem_available_mib: _,
            } => {
                Self::take_probe_in(st, runner, facts.as_ref(), features, now);
                if let Some(r) = st.runners.get_mut(runner) {
                    // the key facts are replaced whole; none: no facts, or none read (no lookup is made on a guess)
                    r.key_facts = facts
                        .as_ref()
                        .map(|f| {
                            let mut k = f.key_facts.clone();
                            // the runner's view program: it is in the scheme of every output key (none: no views here)
                            if f.view && !f.view_digest.is_empty() {
                                k.insert(
                                    forseti::unitkey::VIEW_DIGEST_FACT.to_string(),
                                    f.view_digest.clone(),
                                );
                            }
                            k
                        })
                        .filter(|k| !k.is_empty());
                    // an answer without facts (the contract failed) says nothing of the network: the last facts stay
                    if let Some(f) = &facts {
                        r.net = f.net.clone();
                    }
                }
                if let Some(c) = st.runners.get_mut(runner).and_then(|r| r.check.as_mut()) {
                    c.facts.probed = true;
                    // what the runner lacks is a fact; what its tools did not answer in time is not
                    c.facts.missing = missing
                        .iter()
                        .filter(|m| !m.late)
                        .map(|m| m.what.clone())
                        .collect();
                    c.facts.late = missing
                        .iter()
                        .filter(|m| m.late)
                        .map(|m| m.what.clone())
                        .collect();
                    c.facts.limits = limits;
                    // the probe's facts carry the free space only: the floor is its 20 GB part; an answer without
                    // facts has no reading of it (never 0 GB)
                    c.facts.disk_free_gb = facts.map(|f| f.disk_free_gb);
                }
                return;
            }
            Frame::Started { r, .. } => {
                // a keyed job's keys go below, after `started` only, one frame each
                let keyed = st.job(&r.job).is_some_and(|j| !j.place.keys.is_empty());
                let current = st.attempts.frame_ok(runner, &r) == Some(false);
                // its expected end counts from its start
                if current && let Some(o) = st.on.get_mut(&r.job) {
                    o.since = now;
                }
                let job = r.job.clone();
                let effects = st.attempts.step(
                    now,
                    AEvent::Started {
                        runner: runner.into(),
                        r: r.clone(),
                    },
                );
                self.apply(b, st, effects, now, out);
                // the attempt runs: the store says so, so a restart reads `running`, never `offered`
                self.sync_phase(b, st, &job, &BTreeMap::new(), now, out);
                Self::put_attempts(st, &job);
                if keyed && current {
                    self.started_keyed(b, st, &r, now, out);
                }
                return;
            }
            // the runner's controller froze the attempt (allocator design, 5.3.5), or a user's pause took, and the runner says
            // so: a fact the job store's one writer records as the phase `Frozen`; an attempt the hub does not hold as running
            // there changes nothing. A controller's freeze has a backstop deadline of the box and `freeze-max`: the runner
            // ends a freeze past `freeze-max` itself, and the deadline ends the job only when the runner never says more.
            Frame::Froze {
                r,
                need_mib,
                signal,
                pct,
                box_left_s,
                by,
                for_prio,
                ..
            } => {
                if st.attempts.frame_ok(runner, &r) == Some(false) {
                    let (why, deadline) = match by {
                        Some(by) => (
                            crate::runners::job::phase::FrozenWhy::User { by },
                            now.saturating_add(box_left_s),
                        ),
                        None => {
                            // a freeze by the controller is one log line and one notice, with its signal and value
                            let why = match (signal, for_prio) {
                                (_, Some(p)) => {
                                    format!("for a waiting job of priority {}", p.number())
                                }
                                (Some(s), None) => {
                                    format!("{} pressure {pct} %", s.pressure_name())
                                }
                                (None, None) => "for memory".to_string(),
                            };
                            self.tell_controller_act(&r.job, runner, "was frozen", &why);
                            (
                                frozen_why(need_mib, signal, pct, for_prio),
                                now.saturating_add(box_left_s)
                                    .saturating_add(st.settings_of(runner, None).freeze_max_s),
                            )
                        }
                    };
                    let fx = st.apply(&r.job, jb::Event::Froze { why, deadline }, now);
                    self.carry(b, st, fx, None, now, out);
                }
                return;
            }
            // the runner's controller let the frozen attempt go on: the job runs, and its time box grows by the frozen time
            // (frozen time is not run time)
            Frame::Thawed { r, frozen_ms } => {
                if st.attempts.frame_ok(runner, &r) == Some(false) {
                    let box_s = st
                        .attempts
                        .attempt(&r.job, r.attempt)
                        .map_or(0, |a| a.box_s);
                    if box_s > 0 {
                        st.attempts.boxed(&r, box_s + frozen_ms / 1000);
                    }
                    let fx = st.apply(&r.job, jb::Event::Thawed, now);
                    self.carry(b, st, fx, None, now, out);
                }
                return;
            }
            Frame::KeyUse { r, name, at } => {
                // the runner's word: recorded as runner-reported, for an attempt the hub placed there only
                if st.attempts.frame_ok(runner, &r).is_some()
                    && let Some(row) = keys::row(
                        runstav::methods::runners::AuditKind::Use,
                        &r,
                        &name,
                        runner,
                        if at > 0 { at } else { now },
                    )
                {
                    self.keys.record(row);
                }
                AEvent::FrameFrom {
                    runner: runner.into(),
                    r,
                }
            }
            Frame::Finished { r, result } => {
                let job = r.job.clone();
                let mut steps = super::kinds::Steps::begin("finished");
                // a job ended there: what it refused for its threads, slot family, island, output folders or
                // while its disk guard freed space (the job's end is an event that guard passes run on) is given again
                Self::busy_may_end(st, runner);
                steps.step("held jobs ended");
                self.end_redaction(st, runner, &r);
                steps.step("redaction ended");
                let late = st.attempts.frame_ok(runner, &r) == Some(true)
                    || st
                        .attempts
                        .attempt(&r.job, r.attempt)
                        .is_some_and(|a| !a.state.open());
                steps.step("late looked up");
                let effects = st.attempts.step(
                    now,
                    AEvent::Finished {
                        runner: runner.into(),
                        r: r.clone(),
                        result: result.clone(),
                    },
                );
                steps.step("attempt stepped");
                if late && effects.iter().any(|e| matches!(e, Effect::KeepLate { .. })) {
                    let path = self
                        .exec_root
                        .join(&job)
                        .join(format!("result.{}.json", r.attempt));
                    let text = result.to_string();
                    Self::file_effect(
                        st,
                        "a late result kept",
                        move |b| {
                            if let Err(e) = eitri::fs::write(b, &path, text) {
                                tracing::warn!("runners: {}: {e}", path.display());
                            }
                        },
                        None,
                    );
                    out.push(Outcome::Late {
                        id: job.clone(),
                        attempt: r.attempt,
                        result,
                    });
                }
                // the result is recorded: the runner's folder of it may go
                let recorded = effects
                    .iter()
                    .any(|e| matches!(e, Effect::Verdict { .. } | Effect::KeepLate { .. }));
                if recorded && let Some(rr) = st.runners.get(runner) {
                    rr.session.send(Frame::Done { r });
                }
                steps.step("late result kept");
                Self::put_attempts(st, &job);
                steps.step("attempts kept");
                self.apply(b, st, effects, now, out);
                steps.step("effects applied");
                steps.end(&job);
                return;
            }
            Frame::Returned {
                r,
                what,
                offset,
                total,
                sha256,
                left,
                kept,
                bytes,
            } => {
                // what the current attempt returned only: a late one's is never applied
                if st.attempts.frame_ok(runner, &r) == Some(false) {
                    let piece = Piece {
                        what: &what,
                        offset,
                        total,
                        sha256: &sha256,
                        left: &left,
                        kept,
                        bytes: &bytes,
                    };
                    if let Err(e) = self.returned_piece(b, &r, piece) {
                        tracing::warn!("runners: {runner}: {} returned {what}: {e}", r.job);
                    }
                }
                AEvent::FrameFrom {
                    runner: runner.into(),
                    r,
                }
            }
            Frame::Row { r, name, verdict } => {
                // a row counts for an attempt the hub placed there with that nonce, its job's current one or a late
                // one, until the job's verdict is recorded
                if st.attempts.frame_ok(runner, &r).is_some() && st.job(&r.job).is_some() {
                    self.record_row(st, &r, &name, &verdict, runner);
                }
                AEvent::FrameFrom {
                    runner: runner.into(),
                    r,
                }
            }
            Frame::Units {
                r,
                text,
                err,
                phase,
                programs,
                no_key,
            } => {
                let said = units::UnitsSaid {
                    text: &text,
                    err: err.as_deref(),
                    phase,
                    programs: &programs,
                    no_key: &no_key,
                };
                self.units_listed(st, runner, &r, &said, now);
                return;
            }
            // the start of its `serve`, before its `hello-ok`: the first step is said (it waits for the old one, most
            // often), the last one is kept for the line of a link that does not settle
            Frame::Starting { step } => {
                if let Some(r) = st.runners.get_mut(runner) {
                    if r.link.start_step().is_none() && !r.link.up() {
                        tracing::info!("runners: {runner}: its serve starts: {step}");
                    }
                    r.link.starting(step);
                }
                return;
            }
            Frame::Preempting { .. } => {
                if let Some(r) = st.runners.get_mut(runner) {
                    r.link.preempting();
                }
                AEvent::Preempting {
                    runner: runner.into(),
                }
            }
            // the machine's ceiling changed there (a new `machine` frame): the runner's word, as at its hello
            Frame::Ceiling { mib } => {
                if let Some(r) = st.runners.get_mut(runner) {
                    r.ceiling_mib = (mib > 0).then_some(mib);
                    // the last state's copy follows in the same write (audit D8): one ceiling for every test
                    if let Some(ready) = r.ready.as_mut() {
                        ready.state.ceiling_mib = mib;
                    }
                }
                return;
            }
            // folders of its output pool came free there: the jobs that wait for one of them may start now
            Frame::OutputsFree { folders } => {
                Self::outputs_may_end(st, runner, &folders);
                return;
            }
            // the runner's settle view, whole: `jobs why` reads it
            Frame::Settle { folders } => {
                if let Some(r) = st.runners.get_mut(runner) {
                    r.settle = folders;
                }
                return;
            }
            // this machine's disk is the hub's own pass's (`tick_jobs`): the one writer of the register's `local`
            Frame::Disk(_) if runner == LOCAL => {
                return;
            }
            Frame::Disk(rep) => {
                // a pass ended there: what it refused while it freed space is offered again
                // what its own guard removed: those artifact copies are gone
                let gone: Vec<(String, Option<String>, String)> = st
                    .disk
                    .vanished(runner, &rep)
                    .into_iter()
                    .map(|id| (id, None, "the runner's guard removed it".to_string()))
                    .collect();
                self.evicted_copies(b, st, runner, &gone, now);
                Self::disk_may_end(st, runner, &rep);
                st.disk.report(runner, &rep, now);
                self.tell_disk_notices(st);
                // the runner plans its own disk: the hub keeps the view and sends the pins, never an order
                // (placement spec §7.1)
                Self::send_pins(st, runner);
                Self::send_policy(st, runner, &rep);
                return;
            }
            Frame::Reclaimed { order, plan } => {
                st.disk.reclaimed(order, plan);
                return;
            }
            Frame::Evicted { order, done } => {
                let each: Vec<(String, Option<String>, String)> = done
                    .iter()
                    .map(|d| (d.id.clone(), d.refused.clone(), d.why.text()))
                    .collect();
                self.evicted_copies(b, st, runner, &each, now);
                // what the runner removed may hold an input the hub thinks synced there: the list ends, and the next
                // job's sync asks the runner what it has (audit D11)
                if !done.is_empty()
                    && let Some(r) = st.runners.get_mut(runner)
                {
                    r.synced.clear();
                }
                st.disk.evicted(runner, order, &done);
                return;
            }
            f @ (Frame::Telemetry { .. } | Frame::TelemetryRanged { .. }) => {
                // a viewer that is gone: its runner stops sending
                for (id, gone) in st.telemetry.heard(runner, f) {
                    if let Some(r) = st.runners.get(&gone) {
                        r.session.send(Frame::TelemetryUnwatch { id });
                    }
                }
                return;
            }
            f => match f.job() {
                Some(r) => AEvent::FrameFrom {
                    runner: runner.into(),
                    r: r.clone(),
                },
                None => return,
            },
        };
        let whole = matches!(ev, AEvent::Hello { .. } | AEvent::Preempting { .. });
        let effects = st.attempts.step(now, ev);
        let jobs = jobs_of(&effects);
        self.apply(b, st, effects, now, out);
        // a hello reattaches the runner's attempts, a frame of one may be its admission
        if whole {
            self.sync_runner(b, st, runner, &reported, now, out);
        }
        for j in &jobs {
            self.sync_phase(b, st, j, &BTreeMap::new(), now, out);
        }
        for j in jobs {
            Self::put_attempts(st, &j);
        }
    }

    /// What RUNNER's disk must keep: active, what its open attempts use (their folders, slots and build dirs); pinned,
    /// the slots the queued jobs will check out (§4.8), and the user's pins ([`super::disk::DiskRegister::pins_for`]).
    pub(super) fn disk_pins(st: &mut Core, runner: &str) -> forseti::disk::Pins {
        let mut running = BTreeSet::new();
        let mut needed = BTreeSet::new();
        for j in st.store.live_arcs() {
            let id = &j.id;
            let sid = j
                .input
                .is_some()
                .then(|| sleipnir::sync::slot::SlotFamily::of(&j.spec).id());
            // the artifacts a job names are kept while it is queued (pinned) or running (active), in the role's partition
            let arts: Vec<String> = j
                .spec
                .artifacts
                .iter()
                .flat_map(|u| {
                    forseti::artifact::item_ids(
                        j.spec.project.as_str(),
                        &u.kind,
                        j.spec.role,
                        &u.key,
                    )
                })
                .collect();
            // the toolchain its pool folders are keyed by (an image artifact's key or a pulled image's platform digest):
            // the runner keeps the warm folders of a toolchain a live job names, and takes those of any other first
            let toolchain = j
                .spec
                .derived
                .toolchain
                .as_ref()
                .map(|t| format!("{}{t}", sleipnir::sync::outputs::TOOLCHAIN_PIN));
            match st.attempts.current(id) {
                Some((n, a)) if a.runner == runner && a.state.open() => {
                    running.extend(arts);
                    running.extend(toolchain);
                    // the caches it mounts are kept while it runs, whatever their budget says
                    running.extend(sleipnir::sync::cache::mounted_item_ids(
                        &j.spec,
                        &format!("{id}.{n}"),
                    ));
                    running.insert(format!("jobs/{id}.{n}"));
                    if let Some(sid) = sid {
                        running.insert(format!("slot:{sid}"));
                        running.insert(format!("build:{sid}"));
                    }
                }
                _ if j.phase.queued() => {
                    needed.extend(arts);
                    needed.extend(toolchain);
                    needed.extend(sid.map(|s| format!("slot:{s}")))
                }
                _ => {}
            }
        }
        // the measured cost of each artifact copy there, from the artifact table (its one holder): the runner's plan values
        // the copy by it in place of a prior
        let costs = astore::on(&st.store, runner)
            .into_iter()
            .filter_map(|(k, _)| {
                let row = astore::row(&st.store, &k.project, &k.key, k.variant)?;
                (row.cost_s > 0.0).then(|| {
                    let id = forseti::artifact::item_id(
                        k.variant,
                        &k.project,
                        &forseti::ArtifactKey(k.key.clone()),
                    );
                    (id, row.cost_s.round() as u64)
                })
            })
            .collect();
        st.disk.pins_for(runner, &needed, &running, costs)
    }

    /// RUNNER hears its pins, once it said hello on its current link (before, it can't read them).
    pub(super) fn send_pins(st: &mut Core, runner: &str) {
        if st
            .runners
            .get(runner)
            .is_none_or(|r| r.hello_link != r.session.id())
        {
            return;
        }
        let pins = Self::disk_pins(st, runner);
        if let Some(r) = st.runners.get(runner) {
            r.session.send(Frame::Pins { pins });
        }
    }

    /// RUNNER hears the policy it is owed after its report REP: the hub's for its disk, when the runner keeps another.
    fn send_policy(st: &mut Core, runner: &str, rep: &forseti::disk::DiskReport) {
        let Some(policy) = st.disk.policy_owed(runner, rep) else {
            return;
        };
        if let Some(r) = st.runners.get(runner) {
            r.session.send(Frame::DiskPolicy {
                hash: policy.hash.clone(),
                policy: Box::new(policy),
            });
        }
    }

    /// Every runner hears its pins: a job entered the queue or ended, so what each must keep changed (placement spec
    /// §7.2).
    pub(super) fn send_pins_all(st: &mut Core) {
        let runners: Vec<String> = st.runners.keys().cloned().collect();
        for runner in runners {
            Self::send_pins(st, &runner);
        }
    }

    /// What JOB's ATTEMPT on RUNNER returned to put back, when it declared `writes` or `outputs`.
    fn back_of(
        &self,
        st: &Core,
        job: &str,
        attempt: u32,
        runner: Option<&str>,
    ) -> Option<returned::Back> {
        let (j, runner) = (st.job(job)?, runner?);
        if j.place.writes.is_empty() && j.spec.outputs.is_empty() {
            return None;
        }
        let a = st.attempts.attempt(job, attempt)?;
        Some(returned::Back {
            writes: j.place.writes.clone(),
            worktree: st.frozen(&j).map(|f| f.worktree.clone()),
            from: JobRef {
                job: job.into(),
                attempt,
                nonce: a.nonce,
            },
            runner: runner.into(),
            trust: st.runners.get(runner)?.r.trust,
        })
    }

    /// A piece of what attempt R returned, written at its offset into the job's [`returned_file`]: the first piece
    /// starts it afresh (and writes what was left out, or that it was kept on the runner), the last is checked against
    /// its size and sha256 before it becomes the whole. A piece that doesn't follow on is refused.
    fn returned_piece(&self, b: &saman::Blocking, r: &JobRef, p: Piece<'_>) -> std::io::Result<()> {
        use sha2::Digest;
        use std::io::{Error, ErrorKind};
        if !matches!(p.what, "patch" | "outputs") {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "not a kind the hub takes",
            ));
        }
        let dir = self.exec_root.join(&r.job);
        let file = |ext: &str| returned_file(&dir, p.what, ext);
        if p.offset == 0 {
            // the job's folder holds its log once a line came; a job that printed nothing has none yet
            eitri::fs::create_dir_all(b, &dir)?;
            forget_returned(b, &dir, p.what);
            if !p.left.is_empty() {
                let lines: String = p
                    .left
                    .iter()
                    .map(|(path, why)| format!("{path}: {why}\n"))
                    .collect();
                eitri::fs::write(b, file(".left"), lines)?;
            }
            if p.kept {
                return eitri::fs::write(b, file(".kept"), format!("{}\n", p.total));
            }
        }
        let part = file(".part");
        let have = eitri::fs::metadata(b, &part).map_or(0, |m| m.len());
        if have != p.offset {
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!(
                    "a piece at byte {}, where the copy ends at {have}",
                    p.offset
                ),
            ));
        }
        append_end(b, &part, p.bytes)?;
        if p.offset + (p.bytes.len() as u64) < p.total {
            return Ok(());
        }
        let whole = eitri::fs::read(b, &part)?;
        if whole.len() as u64 != p.total || sha2::Sha256::digest(&whole)[..] != p.sha256.0[..] {
            annall::done(eitri::fs::remove_file(b, &part), "std::fs::remove_file");
            return Err(Error::new(
                ErrorKind::InvalidData,
                "its size or sha256 isn't what the runner announced",
            ));
        }
        eitri::fs::rename(b, &part, file(""))
    }

    /// The second transition of a requeue of JOB's attempt N whose job's suite reads rows (the first kept and read the
    /// attempt's LOG on the queue's file thread): the rows it shows are recorded, so the next attempt runs only the rest;
    /// with every listed row done the job ends from them, judged as a finish is; else it goes back to the queue for WHY.
    /// A job that moved on meanwhile (stopped, ended, another attempt) changes nothing. The outcomes are this
    /// transition's own: they go out with its batch, after the ack of the rows' write and the transition, never at a
    /// later tick.
    fn requeued_with_rows(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        r: RowsRequeue<'_>,
        log: &[u8],
    ) -> Vec<Outcome> {
        let RowsRequeue { job, n, suite, why } = r;
        let now = crate::clock::wall_secs() as u64;
        let Some(j) = st
            .job(job)
            .filter(|j| j.attempt == n && j.phase.ended().is_none() && !j.phase.queued())
        else {
            return vec![];
        };
        let mut out = vec![];
        self.rows_from_log(st, job, n, &suite.parser, log);
        if selects_rows(&j.spec, Some(suite)) {
            let done = st.rows.get(job).map(Rows::done).unwrap_or_default();
            if forseti::split::remaining_rows(&suite.listed, &done).is_empty() {
                let rows = st.rows.remove(job).unwrap_or_default();
                let ran = json!({"verdict": "Pass"});
                let mut result = merged(&ran, &rows, &j.spec, Some(suite));
                // the attempt that ran is the latest one that gave a row: attempt N may be an offer that was refused
                let (n, runner) = match rows.latest() {
                    Some((ran, machine)) => (ran, Some(machine)),
                    None => (n, st.attempts.attempt(job, n).map(|a| a.runner.clone())),
                };
                let shared = Self::shared_of(st, runner.as_deref(), &result);
                let mut evidence = Self::evidence_of(st, job, &mut result, runner.as_deref());
                evidence.ran_on = runner.clone();
                if let (true, Some(r)) = (evidence.facts_changed(), runner.as_deref()) {
                    Self::reprobe(st, r);
                }
                let ran = Ran {
                    attempt: n,
                    verdict: verdict_of(&result).unwrap_or(forseti::Verdict::Pass),
                    result,
                    shared,
                    machine: runner,
                    back: None,
                    evidence,
                    oom: None,
                };
                self.ended_there(b, st, job, ran, now, &mut out);
                // the jobs that waited for it may start
                self.tick_soon();
                return out;
            }
        }
        let fx = st.apply(job, jb::Event::Requeued(why), now);
        self.carry(b, st, fx, None, now, &mut out);
        // the requeued job is placed again at the next tick
        self.tick_soon();
        out
    }

    /// The shared runner that a job's result is labelled with (the label keeps the result out of a gate): RUNNER, the last
    /// one, or the machine of any row of RESULT that counts. A runner that was removed counts as shared, because its trust
    /// cannot be told.
    fn shared_of(st: &Core, runner: Option<&str>, result: &Value) -> Option<String> {
        let shared = |name: &str, gone: bool| {
            st.runners
                .get(name)
                .map_or(gone, |x| x.r.trust == RunnerTrust::Shared)
        };
        let of_rows = result["rows"].as_array().into_iter().flatten();
        runner
            .filter(|r| shared(r, false))
            .or_else(|| {
                of_rows
                    .filter_map(|r| r["machine"].as_str())
                    .find(|m| *m != LOCAL && shared(m, true))
            })
            .map(str::to_string)
    }

    /// Attempt R on RUNNER sent its result: its log's redactor gives back what it held, and the heuristic's notices
    /// (never a change to the log) go to the user, read off the queue's lock.
    pub(super) fn end_redaction(&self, st: &mut Core, runner: &str, r: &JobRef) {
        st.keyed.remove(&(r.job.clone(), r.attempt));
        let Some(late) = st.attempts.frame_ok(runner, r) else {
            return;
        };
        let path = log_file(&self.exec_root, r, late);
        let tail = self
            .redactors()
            .remove(&(r.job.clone(), r.attempt))
            .map(|mut rd| rd.r.finish())
            .unwrap_or_default();
        let origin = (!late).then(|| self.origin_line(st, &r.job)).flatten();
        // the log's held tail, then the heuristic's notices read off the whole log: file work, on the queue's file thread
        let notices = (!is_canary(&r.job)).then(|| {
            (
                self.keys.clone(),
                r.job.clone(),
                r.attempt,
                runner.to_string(),
            )
        });
        Self::file_effect(
            st,
            "a redacted log's end",
            move |b| {
                if !tail.is_empty()
                    && let Err(e) = append_end(b, &path, &tail)
                {
                    tracing::warn!("runners: {}: {e}", path.display());
                }
                if let Some(line) = origin {
                    keyed::say_in_log(b, &path, &line);
                }
                let Some((keys, job, attempt, runner)) = notices else {
                    return;
                };
                let log = eitri::fs::read(b, &path).unwrap_or_default();
                let found = redact::notices(&log);
                // one notice per log: the first line, and how many more
                if let Some(first) = found.first() {
                    let text = match found.len() - 1 {
                        0 => first.clone(),
                        more => format!("{first} (and {more} more lines)"),
                    };
                    keys.tell_event(
                        "notice",
                        json!({
                            "source": "hub",
                            "level": "warning",
                            "key": format!("runners-log-{job}-{attempt}"),
                            "life": "event",
                            "text": format!("job {job} on {runner}: {text}"),
                        }),
                    );
                }
            },
            None,
        );
    }

    /// Starts admitted attempt R on RUNNER ([`Queue::start_frame`]). A keyed job's log is redacted from its first byte.
    fn start(&self, b: &saman::Blocking, st: &Core, runner: &str, r: &JobRef) {
        let j = st.job(&r.job);
        if let Some(names) = j.as_ref().map(|j| &j.place.keys).filter(|n| !n.is_empty()) {
            self.new_redactor(b, st, r, &self.keys.values(&r.job, names), false);
        }
        if let Some(rr) = st.runners.get(runner) {
            // a unit-keyed stage: the runner lists the units in its container first and waits for `units-plan`
            let list = j
                .as_ref()
                .and_then(|j| j.place.pack.as_ref())
                .and_then(|p| p.units.as_ref())
                // a filtered run looks nothing up, but an output-keyed stage builds on the runner's word for each run
                .filter(|u| !u.filtered || u.output.is_some())
                .map(|u| (u.list.clone(), u.output.clone()));
            if let Some((argv, output)) = list {
                rr.session.send(Frame::UnitsAsk {
                    r: r.clone(),
                    argv,
                    output,
                });
            }
            rr.session.send(Self::start_frame(st, runner, r));
        }
    }

    /// What a finished stage job gives the pass index with its end: each unit it ran that passed, from the plan kept
    /// beside the job and the rows of its RESULT. Nothing for a run that did not go to its end (a timeout, a kill, a
    /// crash, an eviction or an infra stop left rows half written), for a machine that is not the user's (a shared
    /// runner's word is no pass: MACHINE is where it ran, none for here), and for a job that kept no plan. The recording
    /// leaves RESULT here, unread: the job store's thread reads it (the owner reads only its facts).
    pub(super) fn evidence_of(
        st: &Core,
        job: &str,
        result: &mut Value,
        machine: Option<&str>,
    ) -> jb::Evidence {
        // moved, not copied: a recording is tree-sized, and the owner answers in 100 ms
        let raw = result
            .as_object_mut()
            .and_then(|o| o.remove("recorded"))
            .filter(|v| !v.is_null());
        let result = &*result;
        let none = jb::Evidence::default();
        let Some(j) = st.job(job) else {
            return none;
        };
        let Some(pack) = j.place.pack.as_ref() else {
            return none;
        };
        // a traced stage's end that makes no evidence says why in its stage row (`jobs reads`, the warning of `jobs check`)
        let traced = pack.stage_id.recorded.is_some();
        let unrecorded = |why: jb::recorded::NotRecorded| {
            if !traced {
                return jb::Evidence::default();
            }
            jb::Evidence {
                recorded: jb::recorded::RecordedEvidence {
                    stage: Some(why.stats(&pack.stage_id.stage)),
                    ..jb::recorded::RecordedEvidence::default()
                },
                ..jb::Evidence::default()
            }
        };
        let Some(verdict @ (forseti::Verdict::Pass | forseti::Verdict::Red)) = verdict_of(result)
        else {
            return unrecorded(jb::recorded::NotRecorded::DidNotEnd);
        };
        let mine = Self::mine_names(st);
        let is_mine = |m: &str| m == LOCAL || mine.iter().any(|n| n == m);
        // a row an earlier attempt got from another runner is not the user's machines' word either
        let foreign = result
            .get("rows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| r.get("machine").and_then(Value::as_str))
            .any(|m| !is_mine(m));
        if foreign || machine.is_some_and(|m| !is_mine(m)) {
            return unrecorded(jb::recorded::NotRecorded::ForeignMachine);
        }
        // an output-keyed stage's run that the hub never planned says so
        let output_keyed = pack.stage_id.output.is_some();
        let unplanned = (
            forseti::passkey::PROJECT.to_string(),
            forseti::unitkey::Unkeyed::PlanTimeout,
        );
        // the stage row `jobs check` reads its warning from: an output-keyed stage that passed and keyed no unit says so
        let keyed_none = || jb::recorded::RecordedEvidence {
            stage: Some(jb::recorded::NotRecorded::NoOutputKey.stats(&pack.stage_id.stage)),
            ..jb::recorded::RecordedEvidence::default()
        };
        let passed = verdict == forseti::Verdict::Pass;
        let kept = st.store.plan_of(job);
        // no plan, or one that says why this run records nothing (the hub said it in its log at the plan)
        let off = kept.as_ref().is_none_or(|l| l.off.is_some());
        if output_keyed && off {
            use forseti::unitkey::Unkeyed;
            let why = kept.and_then(|l| l.off);
            return jb::Evidence {
                no_key: if why.is_none() {
                    vec![unplanned]
                } else {
                    vec![]
                },
                recorded: if passed && why != Some(Unkeyed::Filtered) {
                    keyed_none()
                } else {
                    jb::recorded::RecordedEvidence::default()
                },
                ..jb::Evidence::default()
            };
        }
        let Some(listed) = kept.filter(|l| l.off.is_none()) else {
            return unrecorded(jb::recorded::NotRecorded::NoPlan);
        };
        // a traced stage has one key for every unit (its fixed part), and its pass record is the manifest, not a declared
        // pass; any other has the keys its listing made (on the job store's thread): the owner walks no tree here
        let lookup = listed.fixed.clone();
        let (tree_keys, mut tree_only) = (listed.tree_keys.clone(), listed.tree_only.clone());
        let keys = if traced {
            let k = lookup.clone().unwrap_or_default();
            listed
                .units
                .iter()
                .map(|u| (u.name.clone(), k.clone()))
                .collect()
        } else {
            listed.keys
        };
        let run = super::unitcache::Run {
            keys,
            units: listed.units,
            record: listed.record,
            cached: vec![],
            whole: listed.whole,
            fixed: lookup.clone(),
            keep_going: pack.units.as_ref().is_some_and(|u| u.keep_going),
            ..Default::default()
        };
        let rows = super::unitcache::rows_of(result);
        let mut ran = super::unitcache::recordable(&run, &rows, passed);
        // a unit whose view the runner's wrapper could not make ran with no view: it records nothing, of either key
        let failed = super::unitcache::view_failures(result);
        ran.retain(|(u, _, _)| !failed.contains_key(u));
        // the plan came after the runner's deadline: the job ran whole, with no view, so no output key is true of it
        // (the runner says that the attempt had a view table)
        let viewed = result["views"].as_bool() == Some(true);
        let late = output_keyed
            && !run.record.is_empty()
            && if listed.parts.is_empty() {
                run.keys.is_empty()
            } else {
                !viewed
            };
        if late {
            ran.clear();
        }
        let mut no_key: Vec<(String, forseti::unitkey::Unkeyed)> = failed.into_iter().collect();
        // a report with a suite that no listed unit owns: the listing is short, so the run records nothing and says so
        // (`recordable` gave none); the job's verdict stays its own
        let unlisted = super::unitcache::unlisted(&run, &rows);
        let short = (!unlisted.is_empty()).then(|| {
            tree_only.clear();
            let why = forseti::unitkey::Unkeyed::NotListed(unlisted);
            tracing::warn!("runners: job {job}: no pass record for this run: {why}");
            let stage = jb::recorded::StageStats {
                stage: pack.stage_id.stage.clone(),
                outcome: format!("not recorded ({why})"),
                ..Default::default()
            };
            no_key.push((forseti::passkey::PROJECT.to_string(), why));
            jb::recorded::RecordedEvidence {
                stage: Some(stage),
                ..Default::default()
            }
        });
        if late {
            no_key.push(unplanned);
        }
        // an output-keyed stage that passed and keyed no unit says why, once: its units ran and recorded nothing
        let no_output_key =
            passed && output_keyed && ran.is_empty() && tree_only.is_empty() && !no_key.is_empty();
        if no_output_key {
            let why: Vec<String> = no_key.iter().map(|(u, w)| format!("{u}: {w}")).collect();
            tracing::warn!(
                "runners: job {job}: the output keys of `{}` made no record ({})",
                pack.stage_id.stage,
                why.join(", ")
            );
        }
        let passed_tests: Vec<(String, u32)> =
            ran.iter().map(|(u, _, n)| (u.clone(), *n)).collect();
        let units: Vec<jb::UnitResult> = if traced {
            vec![]
        } else {
            let mut out: Vec<jb::UnitResult> = vec![];
            for (unit, key, tests) in ran {
                // a run whose tests were counted and that has none of this unit; a stage with no report counts none
                let empty = tests == 0 && !rows.is_empty();
                // an output-keyed unit that passed also records its tree key (level 1: the next run skips the build)
                if let Some(tk) = tree_keys.get(&unit).filter(|tk| **tk != key) {
                    out.push(jb::UnitResult {
                        unit: unit.clone(),
                        key: tk.clone(),
                        passed: true,
                        tests,
                        empty,
                    });
                }
                out.push(jb::UnitResult {
                    unit,
                    key,
                    passed: true,
                    tests,
                    empty,
                });
            }
            // a unit with a pass at its output key did not run: only its tree row is new, and only a job that passed
            // says its tree is green
            if passed {
                for unit in &tree_only {
                    if let Some(tk) = tree_keys.get(unit) {
                        out.push(jb::UnitResult {
                            unit: unit.clone(),
                            key: tk.clone(),
                            passed: true,
                            tests: 0,
                            empty: false,
                        });
                    }
                }
            }
            out
        };
        // the recording the runner put in its result (recorded keys): its manifests and what each unit read or lost
        // it is made into evidence on the job store's thread, in the transaction that ends the job: the owner thread
        // does no tree-sized work here (the control plane answers in 100 ms)
        let tree = st
            .store
            .record(job)
            .and_then(|j| j.stage)
            .map(|s| s.tree)
            .unwrap_or_default();
        let pending = if traced {
            let Some(files) = st.store.unit_files(job) else {
                return unrecorded(jb::recorded::NotRecorded::NoPlan);
            };
            let Some(raw) = raw else {
                return unrecorded(jb::recorded::NotRecorded::NoRecording);
            };
            // the facts are the one part read here (a few words); the store's thread reads the rest
            let read: Option<Result<std::collections::BTreeMap<String, String>, _>> =
                raw.get("facts").map(serde::Deserialize::deserialize);
            let facts = match read {
                Some(Ok(facts)) => facts,
                Some(Err(e)) => {
                    tracing::warn!("runners: job {job}: its recording's facts do not read: {e}");
                    return unrecorded(jb::recorded::NotRecorded::BadRecording);
                }
                None => {
                    tracing::warn!("runners: job {job}: its recording has no facts");
                    return unrecorded(jb::recorded::NotRecorded::BadRecording);
                }
            };
            Some(std::sync::Arc::new(jb::recorded::RecordedInput {
                raw,
                facts,
                id: pack.stage_id.clone(),
                files,
                passed: passed_tests,
                lookup,
                keep: st.manifests_per_key(),
                tree,
            }))
        } else {
            None
        };
        jb::Evidence {
            units,
            no_key,
            ran_on: None,
            failure: None,
            cache: None,
            phases: vec![],
            evict: None,
            recorded: match short {
                Some(said) => said,
                None if no_output_key => keyed_none(),
                None => jb::recorded::RecordedEvidence::default(),
            },
            pending,
        }
    }

    /// The `start` of attempt R on RUNNER: the job's image ([`Placement::image_of`]; a canary's: the runner's own), the hosts its
    /// network grant reaches (its proxy there allows those), and the row parser of its suite.
    pub(super) fn start_frame(st: &Core, runner: &str, r: &JobRef) -> Frame {
        let j = st.job(&r.job);
        let image = if is_canary(&r.job) {
            st.runners.get(runner).and_then(|rr| rr.r.image.clone())
        } else {
            j.as_ref()
                .and_then(|j| j.place.image_of(&j.spec).map(String::from))
        };
        // a test job's rows come back as `row` frames when its suite names their parser
        let parser = j
            .as_ref()
            .and_then(|j| j.place.suite.as_ref())
            .map_or_else(|| "exit".to_string(), |s| s.parser.clone());
        // the project's `net` list, for the runner's own check of the hosts (a `NAME@HASH` entry is no host)
        let net = j
            .as_ref()
            .map(|j| {
                st.allow
                    .net_entries(&j.spec.project)
                    .iter()
                    .map(|e| e.normal())
                    .collect()
            })
            .unwrap_or_default();
        let net_hosts = j.map(|j| j.place.net_hosts).unwrap_or_default();
        Frame::Start {
            r: r.clone(),
            image,
            env: vec![],
            net_hosts,
            net,
            // a runner's proxy connects only to public addresses and pins no name
            pins: vec![],
            parser,
        }
    }

    /// Tells RUNNER what attempt R's inputs F are, with the part of the overlay its trust may get; it answers with
    /// what it lacks (`sync-need`).
    fn sync_have(b: &saman::Blocking, st: &mut Core, runner: &str, r: &JobRef, f: &Frozen) {
        let Some(rr) = st.runners.get(runner) else {
            return;
        };
        match sync::overlay_for(b, f, rr.r.trust) {
            Ok(manifest) => {
                rr.session.send(Frame::SyncHave {
                    r: r.clone(),
                    repo: f.repo.clone(),
                    input_key: f.input_key.clone(),
                    commit: f.commit.clone(),
                    tree: f.tree.clone(),
                    manifest,
                });
                st.syncs.entry((r.job.clone(), r.attempt)).or_default();
            }
            Err(why) => Self::give_up(b, st, runner, r, why.message()),
        }
    }

    /// Attempt R's sync can't go on: RUNNER cancels the attempt (its reservation goes there), and why is logged.
    fn give_up(b: &saman::Blocking, st: &mut Core, runner: &str, r: &JobRef, why: &str) {
        tracing::warn!("runners: {}: the sync to {runner} stops: {why}", r.job);
        if let Some(bundle) = st
            .syncs
            .remove(&(r.job.clone(), r.attempt))
            .and_then(|s| s.bundle)
        {
            bundle.end(b);
        }
        if let Some(rr) = st.runners.get(runner) {
            rr.session.send(Frame::Cancel { r: r.clone() });
        }
    }

    /// RUNNER's answer ASK for attempt R: it lacks the commit (an origin fetch, or a bundle), or these BLOBS of the
    /// overlay (sent, then asked again), or nothing (the attempt starts). Its mirror holds REFS.
    fn sync_need(
        &self,
        b2: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        r: &JobRef,
        ask: SyncAsk<'_>,
        now: u64,
    ) {
        let SyncAsk {
            blobs,
            commit,
            refs,
        } = ask;
        let Some(f) = st.frozen_of(&r.job) else {
            return;
        };
        let Some(trust) = st.runners.get(runner).map(|rr| rr.r.trust) else {
            return;
        };
        // the project's deploy key for a runner of the user's, when the hub holds it (one it doesn't is asked for, and
        // the commit goes another way meanwhile)
        let origin_key = st
            .job(&r.job)
            .and_then(|j| j.place.origin_key)
            .filter(|_| commit && trust != RunnerTrust::Shared);
        let origin_cred = origin_key.and_then(|n| self.origin_value(&r.job, runner, n));
        let key = (r.job.clone(), r.attempt);
        let s = st.syncs.entry(key.clone()).or_default();
        s.rounds += 1;
        // a bundle sent before has been taken in, or failed: its file goes, and a new one is made if still needed. One
        // taken in (the runner no longer lacks the commit) times the link: its bytes over the time to this answer
        let taken = s.bundle.take().map(|file| {
            let timed = (file.size, now.saturating_sub(s.sent_at));
            file.end(b2);
            timed
        });
        let taken = taken.filter(|_| !commit);
        if let Some((bytes, secs)) = taken {
            st.learned
                .observe_transfer(runner, forseti::learn::Dir::ToRunner, bytes, secs as f64);
        }
        let s = st.syncs.entry(key.clone()).or_default();
        if s.rounds > SYNC_ROUNDS {
            let why = format!("the runner still lacks the inputs after {SYNC_ROUNDS} rounds");
            return Self::give_up(b2, st, runner, r, &why);
        }
        let Some(rr) = st.runners.get(runner) else {
            return;
        };
        let send = |fr: Frame| rr.session.send(fr);
        if commit {
            let missing = match trust {
                RunnerTrust::Shared => Ok(0),
                _ => sync::missing_bytes(b2, &f.worktree, &f.commit, refs),
            };
            let key_name = origin_cred.as_ref().map(|(n, _)| n.clone());
            let done = missing.and_then(|m| match sync::plan(&f, trust, m, key_name.as_deref()) {
                SyncPlan::Origin { url, cred } => {
                    // the deploy key goes first, in a `key` frame like any key, and the fetch names it
                    let cred = match (cred, origin_cred) {
                        (Some(name), Some((_, value))) => {
                            let sent = send(Frame::Key(hofr::Key {
                                r: r.clone(),
                                name: name.clone(),
                                value: hofr::KeyValue::new(value),
                            }));
                            if sent
                                && let Some(row) = keys::row(
                                    runstav::methods::runners::AuditKind::Sent,
                                    r,
                                    &name,
                                    runner,
                                    now,
                                )
                            {
                                self.keys.record(row);
                            }
                            Some(name)
                        }
                        _ => None,
                    };
                    send(Frame::OriginFetch {
                        r: r.clone(),
                        repo: f.repo.clone(),
                        url,
                        commit: f.commit.clone(),
                        cred,
                    });
                    Ok(None)
                }
                // a push goes as a bundle too, until the hub pushes over the runner's master
                SyncPlan::Bundle { .. } | SyncPlan::Push => {
                    let b = sync::make_bundle(
                        b2,
                        &f.worktree,
                        &f.commit,
                        refs,
                        &f.blobs.join("bundles"),
                    )?;
                    let id = format!("{}.{}", r.job, r.attempt);
                    sync::send_bundle(b2, &send, r, &id, &b, 0)?;
                    Ok(Some(b))
                }
                SyncPlan::Never(why) => Err(villa::Error::refused(why)),
            });
            match done {
                Ok(b) => {
                    if let Some(s) = st.syncs.get_mut(&key) {
                        s.bundle = b;
                        s.sent_at = now;
                    }
                }
                Err(why) => Self::give_up(b2, st, runner, r, why.message()),
            }
            return;
        }
        // only the blobs of this attempt's own overlay, in chunks
        let ours: Vec<[u8; 32]> = sync::overlay_for(b2, &f, trust)
            .unwrap_or_default()
            .iter()
            .filter_map(|e| match e {
                ManifestEntry::File {
                    sha256: Sha256(s), ..
                } => Some(*s),
                ManifestEntry::Deleted { .. } => None,
            })
            .collect();
        let mut failed = None;
        for Sha256(sha) in blobs {
            if !ours.contains(sha) {
                tracing::warn!(
                    "runners: {runner} asked {} for a blob not in its overlay",
                    r.job
                );
                continue;
            }
            if let Err(e) = sync::send_blob(b2, &send, r, &f, sha) {
                failed = Some(e);
                break;
            }
        }
        if let Some(why) = failed {
            return Self::give_up(b2, st, runner, r, why.message());
        }
        if !blobs.is_empty() {
            return Self::sync_have(b2, st, runner, r, &f);
        }
        if let Some(bundle) = st.syncs.remove(&key).and_then(|s| s.bundle) {
            bundle.end(b2);
        }
        // the runner holds these inputs now: a later job of them sends it nothing
        if let Some(rr) = st.runners.get_mut(runner)
            && !rr.synced.contains(&f.input_key)
        {
            rr.synced.push(f.input_key.clone());
            if rr.synced.len() > SYNCED_KEPT {
                rr.synced.remove(0);
            }
        }
        self.start(b2, st, runner, r);
    }

    /// One log line and one notice of a controller's act on JOB on RUNNER (a shed, a freeze): WHAT was done, and WHY
    /// (the signal and its value) (the allocator design, 5.6).
    fn tell_controller_act(&self, job: &str, runner: &str, what: &str, why: &str) {
        let text = format!("job {job} on {runner} {what}: {why}");
        tracing::warn!("runners: {text}");
        self.keys.tell_event(
            "notice",
            json!({
                "source": "hub",
                "level": "warning",
                "key": format!("runners-control-{job}"),
                "life": "event",
                "text": text,
            }),
        );
    }

    /// What the eviction rule needs for job ID's attempt that ended VERDICT on RUNNER: `evict-max` for its key and
    /// machine, and what the runner last said of its memory (its last `ready`: the machine's ladder state as the hub has
    /// it). None for any other verdict, and for a job the store no longer holds.
    fn evict_run(
        st: &Core,
        id: &str,
        verdict: &forseti::Verdict,
        runner: Option<&str>,
    ) -> Option<jb::EvictRun> {
        if !matches!(
            verdict,
            forseti::Verdict::Shed | forseti::Verdict::ContentionOom
        ) {
            return None;
        }
        let j = st.job(id)?;
        let machine = runner.unwrap_or(LOCAL);
        let max = st
            .basis_on(&j.spec, j.place.sizing.as_ref(), machine, j.evictions)
            .settings
            .evict_max;
        let state = match runner
            .and_then(|r| st.runners.get(r))
            .and_then(|r| r.ready.as_ref())
        {
            Some(now) => {
                // the signal and its value that the controller shed it for (the allocator design, 5.6)
                let why = match &now.state.state {
                    forseti::control::State::Shed { reason, .. }
                    | forseti::control::State::Slow { reason, .. }
                    | forseti::control::State::Hold(reason) => format!(
                        "; the controller shed it: {}",
                        super::wait_text(&reason.wait_reason(now.state.mode))
                    ),
                    _ => String::new(),
                };
                format!(
                    "at its last report the machine had {} MiB of memory available and {} MiB free for jobs{why}",
                    now.available_mib, now.state.free_for_jobs_mib
                )
            }
            None => "the machine had reported no memory yet".to_string(),
        };
        Some(jb::EvictRun { max, state })
    }

    /// What the `oom` re-run rule needs for job ID's attempt that ended VERDICT with RESULT on RUNNER (the allocator
    /// design, 5.3.7: a count only): the attempt's cap and `{jobs}`, and the job's own ceiling. None for any other
    /// verdict, and for a job the store no longer holds.
    fn oom_run(
        &self,
        st: &Core,
        id: &str,
        verdict: &forseti::Verdict,
        result: &Value,
        runner: Option<&str>,
    ) -> Option<jb::OomRun> {
        if !matches!(verdict, forseti::Verdict::Oom) {
            return None;
        }
        let j = st.job(id)?;
        let machine = runner.unwrap_or(LOCAL);
        let basis = st.basis_on(&j.spec, j.place.sizing.as_ref(), machine, j.evictions);
        let jobs = result["jobs"].as_u64().unwrap_or(1).max(1) as u32;
        let cap_mib = result["grant"]["mem_cap_mib"].as_u64().unwrap_or(0);
        let peak_mib = result["mem_peak_mib"].as_u64().unwrap_or(0);
        let most_mib = forseti::rerun::reached(peak_mib, cap_mib)
            .then(|| self.most_cap(st, id, basis.settings.runaway_margin_mib))
            .flatten();
        Some(jb::OomRun {
            peak_mib,
            most_mib,
            grant: forseti::OomGrant { cap_mib, jobs },
            ceiling_mib: forseti::ceiling::hard(
                j.spec.mem_mib.max,
                st.runners.get(machine).and_then(|r| r.ceiling_mib),
            ),
            mode: basis.settings.oom_rerun,
            max: basis.settings.oom_rerun_max,
            // shed `evict-max` times: the runner never sheds it again, so its `oom` is the machine's limit
            protected: basis.settings.evict_max > 0 && j.evictions >= basis.settings.evict_max,
        })
    }

    /// Job ID's attempt on a runner ended as RAN says (its rows merged into the result): the store's end (a job the user
    /// stopped ends cancelled, whatever its runner said), and the job layer is told with that result, the runner named.
    ///
    /// What the runner returned (a patch, outputs) is put back first, by the job layer's hook on the file thread
    /// ([`Queue::on_returned`]); the end is decided on the owner after it. So a reader that sees the job ended (a check's
    /// stage, `check-state`, `ended`) sees its patch applied or kept with its card, and its outputs unpacked. A job with
    /// nothing returned ends at once. An attempt that goes back to the queue (shed, `oom`, stalled) puts nothing back: its
    /// result is half of one, and the next attempt's patch is made from the files as they were.
    fn ended_there(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        mut ran: Ran,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        if ran.back.is_some() {
            let (v, ctx) = (ran.verdict.clone(), st.ctx_for(now, id));
            if st.store.goes_back(id, v, &ran.evidence, ran.oom, &ctx) {
                ran.back = None;
            }
        }
        let returner = saman::lock(&self.returner).clone();
        if let (Some(back), Some(put_back), Some(job)) = (ran.back.take(), returner, st.job(id)) {
            let id = id.to_string();
            Self::file_effect(
                st,
                "a runner's returned data put back",
                move |b| put_back(b, &job, back),
                Some(Box::new(
                    move |b: &saman::Blocking, q: &Queue, st: &mut Core, ()| {
                        let mut out = vec![];
                        q.end_there(b, st, &id, ran, crate::clock::wall_secs() as u64, &mut out);
                        out
                    },
                )),
            );
            return;
        }
        self.end_there(b, st, id, ran, now, out);
    }

    /// The end of job ID's attempt on a runner ([`Queue::ended_there`], after what it returned is put back).
    fn end_there(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        ran: Ran,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        st.keep_counts(id, &ran.result);
        let fx = st.apply_ended(id, ran.verdict, &ran.evidence, ran.oom, now);
        // a job that ended before (its stop wait ran out) was told then
        let ended = fx
            .iter()
            .any(|(j, e)| j == id && matches!(e, jb::Effect::Ended(_)));
        self.carry(b, st, fx, Some(id), now, out);
        if !ended {
            // an `oom` that goes back larger, or a build that stalled and runs once more: the next attempt's log starts
            // afresh, this one's is kept as its own
            if let Some(j) = st.job(id)
                && matches!(
                    j.phase,
                    Phase::Ready {
                        why: jb::Why::New(Some(jb::Requeue::Oom | jb::Requeue::Stalled)),
                        ..
                    }
                )
            {
                let dir = self.exec_root.join(id);
                let kept = dir.join(format!("log.{}", ran.attempt));
                Self::file_effect(
                    st,
                    "the oom attempt's log kept",
                    move |b| {
                        annall::done(
                            eitri::fs::rename(b, dir.join("log"), &kept),
                            "eitri::fs::rename",
                        )
                    },
                    None,
                );
            }
            return;
        }
        let mut result = ran.result;
        if let Some(verdict) = st.store.verdict(id)
            && let Some(o) = result.as_object_mut()
        {
            o.insert("verdict".into(), json!(verdict));
        }
        out.push(Outcome::Done {
            id: id.to_string(),
            attempt: ran.attempt,
            result,
            shared: ran.shared,
            machine: ran.machine,
            back: ran.back,
        });
    }

    /// What the attempt protocol's state of job ID's current attempt means for the job's phase, carried to the store:
    /// a runner's `started` is the job's start there, its link lost a detach (for its grace), its `hello` listing it
    /// again a reattach. Verdicts, requeues and losses come as the protocol's effects ([`Queue::apply`]).
    fn sync_phase(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        reported: &BTreeMap<String, jb::Reported>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        if is_canary(id) {
            return;
        }
        let Some(j) = st.job(id) else { return };
        let Some((n, a)) = st.attempts.current(id) else {
            return;
        };
        if n != j.attempt {
            return;
        }
        let ev = match (&j.phase, a.state) {
            (Phase::Offered { .. } | Phase::Starting { .. }, attempts::AttemptState::Running) => {
                jb::Event::Accepted
            }
            (
                Phase::Offered { .. }
                | Phase::Starting { .. }
                | Phase::Running { .. }
                | Phase::Frozen {
                    site: Site::Runner(_),
                    ..
                },
                attempts::AttemptState::Detached { grace_until, .. },
            ) => jb::Event::LinkLost {
                grace_until: Some(grace_until),
            },
            // the runner's own list says whether it holds the attempt frozen (a hello is the only time it says it)
            (Phase::Detached { .. }, attempts::AttemptState::Running) => jb::Event::Reattached {
                frozen: reported.get(id).cloned(),
            },
            _ => return,
        };
        // the attempt starts, or comes back: its quiet clock begins at the hub's own time
        if matches!(ev, jb::Event::Accepted | jb::Event::Reattached { .. }) {
            st.live.begin(id, now);
        }
        let fx = st.apply(id, ev, now);
        self.carry(b, st, fx, None, now, out);
    }

    /// [`Queue::sync_phase`] for every job on RUNNER.
    fn sync_runner(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        runner: &str,
        reported: &BTreeMap<String, jb::Reported>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let on: Vec<String> = st
            .store
            .live_arcs()
            .into_iter()
            .filter(|j| j.phase.runner() == Some(runner))
            .map(|j| j.id.clone())
            .collect();
        for id in on {
            self.sync_phase(b, st, &id, reported, now, out);
        }
    }

    /// Carries out the attempt state machine's EFFECTS: a verdict, a requeue or a loss is its job's event in the store,
    /// what the job layer hears into OUT.
    pub(super) fn apply(
        &self,
        b2: &saman::Blocking,
        st: &mut Core,
        effects: Vec<Effect>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        'effects: for e in effects {
            let mut was_on = None;
            // an attempt that ended, or went back to the queue, syncs no more (its bundle file goes), and holds nothing
            // on its runner as backfill counts it
            if let Effect::Verdict { job, .. }
            | Effect::Requeue { job, .. }
            | Effect::Lost { job } = &e
            {
                was_on = st.on.remove(job);
                // and keeps no live fact of it: its tests and its quiet clock end with this attempt
                st.live.end(job);
                st.syncs.retain(|(j, _), _| j != job);
                // and is sent no more keys; what its redactor held back goes with it (it could begin a key)
                st.keyed.retain(|(j, _), _| j != job);
                self.redactors().retain(|(j, _), _| j != job);
            }
            match e {
                Effect::Verdict {
                    job,
                    attempt,
                    result,
                } => {
                    let mut steps = super::kinds::Steps::begin("verdict");
                    let runner = st.attempts.attempt(&job, attempt).map(|a| a.runner.clone());
                    let verdict = verdict_of(&result)
                        .unwrap_or_else(|| forseti::Verdict::Infra("no verdict".into()));
                    // a fetch that the network failed is infra, not red (a red fetch is final for its key): its preset's
                    // network lines judge its failed step's tail
                    let verdict = match st.job(&job) {
                        Some(j) if !j.spec.derived.net_errors.is_empty() => {
                            super::failure::fetch_verdict(&j.spec, verdict, &result)
                        }
                        _ => verdict,
                    };
                    if is_canary(&job) {
                        self.canary_event(b2, st, &job, jb::Event::verdict(verdict.clone()), now);
                        Self::canary_ended(st, &job, Some(verdict), None, "");
                        continue;
                    }
                    if let Some(r) = &runner {
                        // an attempt that could not start and runs again is no strike: its runner's check is due, which
                        // proves the runner is healthy or benches it (a check that fails is a strike); the end after the
                        // job's last send is the runner's strike
                        let max = st.ctx_for(now, &job).infra_setup_max;
                        if st
                            .job(&job)
                            .is_some_and(|j| jb::infra_retry(&j, &verdict, max))
                        {
                            Self::check_due(st, r, now);
                        } else if !st.job(&job).is_some_and(|j| jb::freeze_rerun(&j, &verdict)) {
                            // (a fail after the runner froze the attempt counts as no fail: allocator design, 5.3.5)
                            Self::strike_of(st, r, &verdict, now);
                        }
                    }
                    steps.step("strike or check due");
                    // the result counts every attempt's rows, a row's latest attempt winning, and says how they split
                    let mut result = result;
                    if let Some(j) = st.job(&job) {
                        let (spec, suite) = (j.spec, j.place.suite);
                        let rows = st.rows.remove(&job).unwrap_or_default();
                        // a run of only some rows says nothing of the whole job's time; a warm start's says so
                        if let Some(r) = &runner
                            && !rows.before(attempt)
                        {
                            let mut ran = result.clone();
                            if let Some(o) = ran.as_object_mut() {
                                o.insert(
                                    "in_place".into(),
                                    was_on.as_ref().is_some_and(|w| w.in_place).into(),
                                );
                            }
                            self.record_run(st, &spec, r, &ran, now);
                            steps.step("run recorded");
                        }
                        result = merged(&result, &rows, &spec, suite.as_ref());
                        steps.step("rows merged");
                    }
                    let shared = Self::shared_of(st, runner.as_deref(), &result);
                    // the units it ran that passed go with its end, in the store's one transaction
                    let mut evidence = Self::evidence_of(st, &job, &mut result, runner.as_deref());
                    if let (true, Some(r)) = (evidence.facts_changed(), runner.as_deref()) {
                        Self::reprobe(st, r);
                    }
                    // what its compiler cache did for it, as the runner read it after the job
                    steps.step("evidence read");
                    evidence.cache = cache_of(&result);
                    // the phases its runner measured for the attempt
                    evidence.phases = jb::phase_rows::of_result(&result);
                    // an eviction by its runner's ladder: the store counts it, and ends the job at `evict-max`
                    evidence.evict = Self::evict_run(st, &job, &verdict, runner.as_deref());
                    // a shed is one log line and one notice, with what the controller shed it for
                    if let Some(ev) = &evidence.evict {
                        self.tell_controller_act(
                            &job,
                            runner.as_deref().unwrap_or(LOCAL),
                            "was shed",
                            &ev.state,
                        );
                    }
                    // what it failed with, from the runner's result (a verdict it says nothing of is filled by the
                    // store's transition)
                    if let Some(j) = st.job(&job) {
                        let boxed = st.attempts.attempt(&job, attempt).map_or(0, |a| a.box_s);
                        let words = j.place.pack.as_ref().map(|p| &p.compile_errors[..]);
                        evidence.failure = super::failure::or_no_compile(
                            super::failure::failure_of(&j.spec, &verdict, &result, boxed),
                            &verdict,
                            words.unwrap_or_default(),
                        );
                    }
                    // what its runner did for its outputs is the job's, kept before the attempt's own record is forgotten
                    // (the attempt ends, or goes back to the queue, and `jobs why` still names the folders it got)
                    if let Some(fact) = result.get("lend") {
                        match sleipnir::sync::outputs::Lend::deserialize(fact) {
                            Ok(fact) => {
                                drop(st.apply(&job, jb::Event::Lent { attempt, fact }, now));
                            }
                            Err(e) => tracing::warn!(
                                "runners: job {job}: the runner's word of its outputs does not read: {e}"
                            ),
                        }
                    }
                    steps.step("failure and lend");
                    let back = self.back_of(st, &job, attempt, runner.as_deref());
                    steps.step("back of");
                    let oom = self.oom_run(st, &job, &verdict, &result, runner.as_deref());
                    steps.step("oom run");
                    let ran = Ran {
                        attempt,
                        verdict,
                        result,
                        shared,
                        machine: runner,
                        back,
                        evidence,
                        oom,
                    };
                    self.ended_there(b2, st, &job, ran, now, out);
                    steps.step("ended there");
                    steps.end(&job);
                }
                // a refused canary never ran: it ends cancelled (the check offers a new one), never back in the queue
                Effect::Requeue { job, .. } if is_canary(&job) => {
                    self.canary_event(
                        b2,
                        st,
                        &job,
                        jb::Event::verdict(forseti::Verdict::Cancelled),
                        now,
                    );
                }
                Effect::Requeue { job, reason } => {
                    let Some(j) = st.job(&job) else {
                        continue;
                    };
                    // the next attempt's log starts afresh; this one's is kept as its own (file work, after the ack)
                    let (dir, n) = (self.exec_root.join(&job), j.attempt);
                    let kept = dir.join(format!("log.{n}"));
                    let why = requeue_of(&reason);
                    let rename = move |b: &saman::Blocking| {
                        annall::done(
                            eitri::fs::rename(b, dir.join("log"), &kept),
                            "eitri::fs::rename",
                        );
                        kept
                    };
                    let Some(suite) = j.place.suite.clone() else {
                        Self::file_effect(st, "a requeued attempt's log kept", rename, None);
                        let fx = st.apply(&job, jb::Event::Requeued(why), now);
                        self.carry(b2, st, fx, None, now, out);
                        continue;
                    };
                    // the rows its log shows have their results, so the next attempt runs only the rest: two
                    // transitions, the log kept and read on the file thread, the rows and the requeue decided on the owner
                    Self::file_effect(
                        st,
                        "a requeued attempt's rows",
                        move |b| {
                            let mut log = eitri::fs::read(b, rename(b)).unwrap_or_default();
                            log.truncate(
                                log.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1),
                            );
                            log
                        },
                        Some(Box::new(
                            move |b: &saman::Blocking, q: &Queue, st: &mut Core, log: Vec<u8>| {
                                let r = RowsRequeue {
                                    job: &job,
                                    n,
                                    suite: &suite,
                                    why,
                                };
                                q.requeued_with_rows(b, st, r, &log)
                            },
                        )),
                    );
                }
                Effect::Lost { job } if is_canary(&job) => {
                    let lost =
                        forseti::Verdict::Infra(forseti::classify::infra::RUNNER_LOST.into());
                    self.canary_event(b2, st, &job, jb::Event::LinkLost { grace_until: None }, now);
                    Self::canary_ended(st, &job, Some(lost), None, "");
                }
                Effect::Lost { job } => {
                    let ev = match st.job(&job).map(|j| j.phase) {
                        Some(Phase::Detached { .. }) => jb::Event::GraceEnded,
                        _ => jb::Event::LinkLost { grace_until: None },
                    };
                    let fx = st.apply(&job, ev, now);
                    self.carry(b2, st, fx, Some(&job), now, out);
                    match st.store.record(&job).map(|j| j.phase) {
                        Some(Phase::Ended(End {
                            how: How::Lost(_), ..
                        })) => out.push(Outcome::Lost { id: job }),
                        Some(Phase::Ended(e)) => out.push(Outcome::Done {
                            id: job,
                            attempt: 0,
                            result: json!({ "verdict": e.verdict }),
                            shared: None,
                            machine: None,
                            back: None,
                        }),
                        _ => {}
                    }
                }
                Effect::Ignore { notice } => tracing::info!("runners: {notice}"),
                Effect::ResumeLog {
                    job,
                    attempt,
                    offset,
                } => {
                    let Some(a) = st.attempts.attempt(&job, attempt) else {
                        continue;
                    };
                    let r = JobRef {
                        job: job.clone(),
                        attempt,
                        nonce: a.nonce,
                    };
                    let runner = a.runner.clone();
                    // a late attempt whose rows the next attempt reruns is stopped, its log and result kept: no row runs to
                    // its end twice. The attempt's own record says it is late: its number alone does not, as the offer after
                    // a refused one has the same number. The job may have ended by now, so its record is read, not the live
                    // job; with the record pruned nothing can use the attempt, and it is stopped too
                    let record = st.store.record(&job);
                    let stop = a.state == super::super::attempts::AttemptState::Requeued
                        && record
                            .as_ref()
                            .is_none_or(|j| selects_rows(&j.spec, j.place.suite.as_ref()));
                    let Some(record) = record else {
                        // nobody knows which keys its log holds, so none of it is taken in. With no attach its runner
                        // sends no end of it: the hub forgets it here, and its next list lets the folder there go
                        self.redactors().remove(&(job.clone(), attempt));
                        st.attempts.drop_late(&job, attempt);
                        st.refresh_routes(&job);
                        if stop && let Some(rr) = st.runners.get(&runner) {
                            rr.session.send(Frame::Cancel { r });
                        }
                        continue;
                    };
                    let live = record.phase.ended().is_none();
                    // a keyed job's log is taken in again only through a redactor of all its keys, from where the
                    // hub's copy ends; with a key not back yet it waits for `runners/keys`
                    let keys = record.place.keys;
                    let copied = self
                        .redactors()
                        .get(&(job.clone(), attempt))
                        .map(|rd| rd.consumed);
                    let offset = 'from: {
                        if keys.is_empty() {
                            break 'from Some(offset);
                        }
                        if copied.is_some() {
                            break 'from copied;
                        }
                        // its log and result wait for the keys that are not here (a restart): they are asked for (of
                        // the user by a card that is never answered from the event); not for a job that has ended
                        let from = self.masked_from(b2, st, &r, &keys).and_then(|from| {
                            if from.is_none() && live {
                                self.want_for_log(st, &runner, &r, &keys)?;
                            }
                            Ok(from)
                        });
                        // and in the jobs service nothing is leased for an ended job, so its log can never be masked
                        let never = !live && self.keys.is_leased();
                        let why = match from {
                            Ok(None) if never => "the job has ended".to_string(),
                            Ok(from) => break 'from from,
                            Err(why) => why,
                        };
                        let no = keyed::Refused { runner, r, why };
                        self.keyless(b2, st, &no, now, out);
                        if stop && let Some(rr) = st.runners.get(&no.runner) {
                            rr.session.send(Frame::Cancel { r: no.r });
                        }
                        continue 'effects;
                    };
                    if let Some(rr) = st.runners.get(&runner) {
                        if let Some(log_offset) = offset {
                            rr.session.send(Frame::Attach {
                                r: r.clone(),
                                log_offset,
                            });
                        }
                        if stop {
                            rr.session.send(Frame::Cancel { r });
                        }
                    }
                }
                Effect::KeepLate { .. } => {}
                Effect::SendCancel { runner, r } => {
                    if let Some(rr) = st.runners.get(&runner) {
                        rr.session.send(Frame::Cancel { r });
                    }
                }
                Effect::SendDone { runner, r } => {
                    if let Some(rr) = st.runners.get(&runner) {
                        rr.session.send(Frame::Done { r });
                    }
                }
            }
        }
    }
}

/// What a runner's `sync_need` frame says it lacks: these BLOBS of the overlay, the COMMIT or not; its mirror holds
/// REFS. What [`Queue::sync_need`] answers.
struct SyncAsk<'a> {
    blobs: &'a [Sha256],
    commit: bool,
    refs: &'a [String],
}

/// A requeue of JOB's attempt N, whose SUITE reads rows, for WHY: what [`Queue::requeued_with_rows`] records.
struct RowsRequeue<'a> {
    job: &'a str,
    n: u32,
    suite: &'a Suite,
    why: jb::Requeue,
}

/// How an attempt on a runner ended: its number, verdict and result, the runner when it is a `shared` one, the runner
/// it ran on, and what it returned to put back.
struct Ran {
    attempt: u32,
    verdict: forseti::Verdict,
    result: Value,
    shared: Option<String>,
    machine: Option<String>,
    back: Option<returned::Back>,
    /// The units it ran that passed: the end's evidence for the store's pass index.
    evidence: jb::Evidence,
    /// For an `oom` attempt: what the re-run rule needs ([`Queue::oom_run`]).
    oom: Option<jb::OomRun>,
}

/// What a runner's list says of a frozen attempt, as the job store's event takes it ([`jb::Event::Reattached`]).
fn reported_of(z: &hofr::FrozenInfo) -> jb::Reported {
    jb::Reported {
        why: match &z.by {
            Some(by) => jb::phase::FrozenWhy::User { by: by.clone() },
            None => frozen_why(z.need_mib, z.signal, z.pct, z.for_prio),
        },
        box_left_s: z.box_left_s,
    }
}

/// Why the runner's controller froze an attempt: for a waiting job of priority FOR_PRIO (a priority freeze), else for
/// SIGNAL at PCT percent; NEED_MIB is the job's need.
fn frozen_why(
    need_mib: u64,
    signal: Option<forseti::control::Signal>,
    pct: u32,
    for_prio: Option<forseti::Priority>,
) -> jb::phase::FrozenWhy {
    match for_prio {
        Some(for_prio) => jb::phase::FrozenWhy::Priority { need_mib, for_prio },
        None => jb::phase::FrozenWhy::Control {
            need_mib,
            signal,
            pct,
        },
    }
}
