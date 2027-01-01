//! A session's cell: the one in-memory owner of its row ([`life::Row`], kept in `asession`), the watch its waiters
//! look at, its timers, and the process that serves it now (a [`Session`], the process half: it holds no row state).
//! The hub's table holds the cells: every session whose row has not ended has one from the hub's start, with or
//! without a process (a closed or exited session stays down until a door brings it back).  A launch lands its process
//! on the cell; the transition that ends the session drops the cell.
//!
//! The doors (a send, a wake, a resume, a stop, a kill, the list) go to the cell.  An event is applied through the
//! process serving it, else on the cell's own core (nothing starts on it with no process).  A launch is single-flight:
//! only the step that took the row to `Resuming` launches; a second door meanwhile joins it ([`life::Effect::Join`]).
//!
//! The process slot has one writer, [`SessionCell::step`]: it holds the process of launch E exactly while the row is
//! `Live{E}`.  Every event that can change the session's life goes through it.
//!
//! Lock order: the hub's table, then the cell's row, then the process's `State`, then the turn core; the slot and the
//! record are leaves.  No `.await` while any is held.

use super::*;

pub struct SessionCell {
    pub id: String,
    /// Changed only by [`life::transition`], through [`Session::locked`] or the cell's own step when no process serves
    /// it ([`SessionCell::apply`]).
    row: Mutex<life::Row>,
    /// The session's one turn core: its queue, holds and turn, owner of what the row copies of them ([`life::Row::keep`]).
    /// It lives as long as the cell, across launches ([`TurnCore::launched`]); each process's `State` shares it.  Last in
    /// the lock order (after the row and the process's state).
    core: Arc<Mutex<TurnCore>>,
    /// Moves at every event applied to the row, and when the process serving it changes: what a joiner waits on.
    life_tx: tokio::sync::watch::Sender<u64>,
    /// The process serving the session (none: none was launched since the hub started, or it is gone), written by
    /// [`SessionCell::step`] only.
    slot: Mutex<Option<Slot>>,
    /// The processes that left the slot and are being cleaned up.
    leaving: tokio::sync::watch::Sender<usize>,
    /// The hub, for what the cell does on its own: a timer, a launch, its end (none until the front is bound).
    host: Arc<crate::host::HubCell>,
    /// What `asession` records of the session (name, profile, role, folder …): a processless cell's snapshot.
    rec: Mutex<Option<Row>>,
    /// The cell itself, for the publish a change arms.
    me: std::sync::Weak<SessionCell>,
    /// A publish is armed and not told yet: the changes that come before it are told by it ([`SessionCell::changed`]).
    armed: AtomicBool,
}

/// What became of a job's result at its session's cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Woke {
    /// It is turn TURN's prompt.
    Started { turn: u64 },
    /// It waits in the queue: behind HOLDS, for the turn that runs (STATUS), or for a process (LIFE).
    Queued {
        status: SessionStatus,
        holds: life::Holds,
        life: life::Life,
    },
    /// The session had it already.
    HeldAlready,
    /// No core took it: the handle it reached runs another launch than the row (LIFE) says.
    Ignored { life: life::Life },
}

/// What the door did with a prompt ([`SessionCell::prompt`]).
enum Taken {
    /// Not taken: asked only when free, and the session is not.
    No,
    /// Taken: FX, what the step asks (a launch, a join).
    Yes { fx: Vec<life::Effect> },
}

/// The settings the session's transitions read, as SETTINGS has them now.
pub(super) fn policy_of(settings: &crate::settings::Settings) -> life::Policy {
    let d = life::Policy::default();
    let after_exit = settings
        .effective("agents.after-exit", None)
        .and_then(|(v, _)| serde_json::from_value(v).ok())
        .unwrap_or(d.after_exit);
    let relaunch_limit = setting_u64(
        settings,
        "agents.relaunch-limit",
        u64::from(d.relaunch_limit),
    )
    .try_into()
    .unwrap_or(d.relaunch_limit);
    let close = setting_u64(settings, "agents.close-idle-after", 1800);
    life::Policy {
        after_exit,
        relaunch_limit,
        close_idle: (close > 0).then(|| close.saturating_mul(1000)),
    }
}

pub(super) fn setting_u64(settings: &crate::settings::Settings, name: &str, default: u64) -> u64 {
    settings
        .effective(name, None)
        .and_then(|(v, _)| v.as_u64())
        .unwrap_or(default)
}

impl SessionCell {
    /// Session ID's cell, its row ROW; HOST is the hub.
    pub fn new(id: &str, row: life::Row, host: Arc<crate::host::HubCell>) -> Arc<SessionCell> {
        let core = Arc::new(Mutex::new(life::core_of(&row)));
        Arc::new_cyclic(|me| SessionCell {
            id: id.to_owned(),
            row: Mutex::new(row),
            core,
            life_tx: tokio::sync::watch::channel(0).0,
            slot: Mutex::new(None),
            leaving: tokio::sync::watch::channel(0).0,
            host,
            rec: Mutex::new(None),
            me: me.clone(),
            armed: AtomicBool::new(false),
        })
    }

    /// The pair of events an editor mirrors the session by, as the snapshot says now.  While the hub ends none goes out:
    /// the snapshot is read at the send and may show the session's own exit, and the editors learn of the end from their
    /// connection's end of file.
    fn publish(&self) {
        if lock(&self.core).ending() {
            return;
        }
        if let Some(front) = self.front() {
            front.agent_hub().list.changed([self.id.clone()]);
        }
        match self.process() {
            Some(p) => p.emit(),
            None => {
                if let Some(front) = self.front()
                    && let Some(snap) = self.snapshot()
                {
                    front.editors().broadcast_agent(
                        &self.id,
                        json!({"id": self.id, "seq": 0, "session": snap}),
                    );
                }
            }
        }
    }

    /// The row as it stands.
    pub fn row(&self) -> life::Row {
        lock(&self.row).clone()
    }

    /// The row as the core keeps it now, with the turn's number and status (a read: nothing is written).
    pub(crate) fn now(&self) -> (life::Row, (u64, SessionStatus)) {
        let mut row = self.row();
        let core = lock(&self.core);
        row.keep(&core);
        (row, (core.turn(), core.status()))
    }

    /// The status the session shows, with a job of its own running (JOBS).
    pub(crate) fn status(&self, jobs: bool) -> SessionStatus {
        let row = self.row();
        life::status_of(&row, &lock(&self.core), jobs)
    }

    /// Where the session is now.
    pub fn life(&self) -> life::Life {
        lock(&self.row).life.clone()
    }

    /// The row, locked: first in the lock order.
    pub(super) fn lock_row(&self) -> MutexGuard<'_, life::Row> {
        lock(&self.row)
    }

    /// The session's core, for a process's state to share.
    pub(super) fn core(&self) -> Arc<Mutex<TurnCore>> {
        self.core.clone()
    }

    /// The row as the core keeps it now ([`life::Row::keep`]), its version moved when that changed it: what the commit
    /// writes (write-through).  Taken under both locks, so of two writes from different tasks the later state has the
    /// newer version, and the older lands never after it ([`store::write`]).
    pub(super) fn sealed(&self) -> life::Row {
        let mut row = lock(&self.row);
        let core = lock(&self.core);
        let before = (row.turn, row.turns, row.holds.clone(), row.queue.clone());
        row.keep(&core);
        if (row.turn, row.turns, &row.holds, &row.queue)
            != (before.0, before.1, &before.2, &before.3)
        {
            row.rev += 1;
        }
        row.clone()
    }

    /// Nothing is told of this session's changes until [`SessionCell::told`]: a start's own changes (its launch, its
    /// rows) come before the start's answer, and an update before it would show the editors a state the answer's
    /// caller has not seen.
    pub fn quiet(&self) {
        self.armed.store(true, Ordering::Release);
    }

    /// The quiet of [`SessionCell::quiet`] ends: the next change is told.
    pub fn told(&self) {
        self.armed.store(false, Ordering::Release);
    }

    /// Whoever waits on this session's life looks again, and the editors are told what the snapshot says after
    /// [`EMIT_EVERY`] (on the hub's clock): the first change arms one publish, and the changes before it are told by it,
    /// so a burst makes one pair of events.  The publish is no transition: it never moves the row's version, and it
    /// runs with a process or without one.
    pub fn changed(&self) {
        self.life_tx.send_modify(|n| *n += 1);
        self.host.moved();
        if !self.armed.swap(true, Ordering::AcqRel)
            && let Some(cell) = self.me.upgrade()
        {
            crate::clock::spawn("session:publish", async move {
                crate::clock::sleep(EMIT_EVERY).await;
                // before the read, so a change during the publish arms the next
                cell.armed.store(false, Ordering::Release);
                cell.publish();
            });
        }
    }

    /// Changes of this session's life: an event applied, its process replaced.
    pub fn watch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.life_tx.subscribe()
    }

    /// The process serving the session now: the one in the slot, which [`SessionCell::step`] alone writes.
    pub fn process(&self) -> Option<Arc<Session>> {
        lock(&self.slot).as_ref().map(|s| s.process.clone())
    }

    /// Is S the process serving the session?  A launch asks after its row has landed: a kill, a stop or a swap may
    /// have taken its process meanwhile.
    pub(super) fn serves(&self, s: &Arc<Session>) -> bool {
        lock(&self.slot)
            .as_ref()
            .is_some_and(|x| Arc::ptr_eq(&x.process, s))
    }

    /// Returns once no process that left this cell is still being cleaned up: its transcript is on the disk, and what
    /// it ends by the session's id (the asks, the presence) has ended.  A launch waits for it.
    pub(super) async fn left(&self) {
        let mut leaving = self.leaving.subscribe();
        let gone =
            async move { annall::done(leaving.wait_for(|n| *n == 0).await.map(drop), "session") };
        tokio::pin!(gone);
        // timer: deadline: a clean-up that hangs tells nobody.  It only says so in the log: no launch goes over it
        tokio::select! {
            _ = &mut gone => return,
            () = crate::clock::sleep(DISK_WITHIN) => tracing::warn!(
                sid = self.id,
                "the process before has not been cleaned up after {} s; the launch waits",
                DISK_WITHIN.as_secs()
            ),
        }
        gone.await;
    }

    /// The process serving the session: now, or once the launch under way installs it (a restart's resume).  An error
    /// when the session has no launch under way (closed, exited, ended).
    pub async fn serving(self: &Arc<Self>) -> Result<Arc<Session>, Error> {
        // watched before the look, so the install is never missed
        let watch = self.watch();
        super::resume::join(self, 0, watch).await
    }

    /// What `asession` records of the session is REC (read back at the hub's start, or written by its start): the hub's
    /// one view of the row, which the row's writers change in the same call as the row (F6b).
    pub(super) fn record(&self, rec: Row) {
        *lock(&self.rec) = Some(rec);
    }

    /// The row's role is ROLE now: [`super::record_role`], the writer of the role, calls it once the row has it.
    pub(super) fn recorded_role(&self, role: &str) {
        if let Some(rec) = lock(&self.rec).as_mut() {
            rec.3 = role.to_owned();
        }
    }

    /// Who the session is, as its row says: its role, its profile and that profile's provider (none: no row read yet).
    pub fn who(&self) -> Option<Who> {
        let profile = lock(&self.rec).as_ref()?.2.clone();
        let provider = self
            .front()
            .and_then(|f| f.settings().find_profile(&profile))
            .and_then(|p| p.ai);
        Some(Who {
            role: Some(self.role()),
            agent: Some(profile),
            provider,
        })
    }

    /// The hub, while it lives.
    fn front(&self) -> Option<Arc<dyn Host>> {
        self.host.get()
    }

    /// The settings the transitions read, as they are now (the defaults before the front is bound).
    fn policy(&self) -> life::Policy {
        self.front()
            .map_or_else(life::Policy::default, |f| policy_of(f.settings()))
    }

    /// EV applied to the session by [`SessionCell::step`] and what it decided done.  The timers it arms are the cell's;
    /// the rest (a launch, a join, an end) returned for the caller, who writes the row first
    /// ([`SessionCell::commit`]).  For an event that takes the process out of the slot, use [`SessionCell::end_by`]:
    /// the caller of this one waits for no process's end.
    pub fn apply(self: &Arc<Self>, ev: life::Event) -> Vec<life::Effect> {
        self.apply_by(ev, By::Door)
    }

    /// [`SessionCell::apply`] for the event of BY.
    pub(super) fn apply_by(self: &Arc<Self>, ev: life::Event, by: By<'_>) -> Vec<life::Effect> {
        let done = self.step(ev, by);
        let (fx, leaving) = self.performed(done);
        if let Some(leaving) = leaving {
            tracing::error!(
                sid = self.id,
                "a process left the session by a step that does not end it"
            );
            let fx = fx.clone();
            crate::clock::spawn("session:left", async move {
                leaving.clean_up(&fx, Going::Killed).await;
            });
        }
        fx
    }

    /// [`SessionCell::end_by`], with LOOK run after the step and before the clean-up: for the row that reads the hub's
    /// count while a process that left is held.
    #[cfg(feature = "test-support")]
    pub async fn end_by_looking(
        self: &Arc<Self>,
        ev: life::Event,
        going: Going,
        look: impl FnOnce() + Send,
    ) {
        let done = self.step(ev, By::Door);
        let (fx, leaving) = self.performed(done);
        look();
        self.clean_up(&fx, leaving, going).await;
    }

    /// The one writer of the process slot, and the one way an event that can change the session's life reaches its row
    /// ([`life::transition`]).  Under the row's lock: EV goes through the process BY names (else, with none, to the row
    /// and the core here), and the slot then follows the row ([`slot_after`]).  So the slot holds the process of launch
    /// E exactly while the row is `Live{E}`, also between two steps.  Nothing is performed here
    /// ([`SessionCell::performed`]).
    ///
    /// Lock order: the hub's table, then the cell's row, then the process's `State`, then the turn core; the slot and
    /// the record (`rec`) are leaves (under the slot only the host's handle and two clean-up counts are taken).  No
    /// `.await` while any is held.  What is called in other crates under these (the queue, the jobs port, the agent's
    /// connection, the pairing door, the asks) does not come back into the row, the state or the core.
    pub(super) fn step(self: &Arc<Self>, ev: life::Event, by: By<'_>) -> Step {
        // the settings the step reads, taken before any lock: the process's, where one takes the step
        let policy = match &by {
            By::Door => self.process().map(|s| s.policy()),
            By::Process(s) | By::Landing { process: s, .. } => Some(s.policy()),
        }
        .unwrap_or_else(|| self.policy());
        let mut row = self.lock_row();
        let (on, arriving, told) = match by {
            By::Door => (self.process(), None, None),
            By::Process(s) => (Some(s.clone()), None, None),
            By::Landing {
                process,
                epoch,
                told,
                hold,
            } => {
                lock(&process.state).epoch = epoch;
                let told = told.map(|item| *item);
                let told =
                    (told.is_some() || hold).then_some(life::Event::Told { item: told, hold });
                (Some(process.clone()), Some(epoch), told)
            }
        };
        let out = match &on {
            Some(s) => {
                let mut st = lock(&s.state);
                // a keyed wake the session holds already (in its queue, its transcript) is not taken twice
                if let life::Event::Wake { item, .. } = &ev
                    && item.key.as_deref().is_some_and(|k| st.holds(k))
                {
                    return Step::default();
                }
                // a prompt is steered when the profile's mode is `steer`
                let ev = match ev {
                    life::Event::Prompt { mut item, if_free } => {
                        item.steer = s.mode == Some(Mode::Steer);
                        life::Event::Prompt { item, if_free }
                    }
                    ev => ev,
                };
                st.policy = policy;
                if let Some(told) = told {
                    st.life_step(ByCell(()), &mut row, told);
                }
                st.life_step(ByCell(()), &mut row, ev)
            }
            None => alone(life::transition(
                &mut row,
                &mut lock(&self.core),
                ev,
                now_ms(),
                &policy,
            )),
        };
        // a launch that the row refused never takes the slot
        let arriving =
            arriving.filter(|&epoch| out.life.contains(&life::Effect::Install { epoch }));
        let (moved, leaving) = self.follow_row(&row, on.as_ref().zip(arriving));
        drop(row);
        if moved {
            self.changed();
        }
        Step { out, on, leaving }
    }

    /// The slot as ROW says it is ([`slot_after`]), with ARRIVING the process of a launch that lands; whether it moved,
    /// and the process that left.  Its clean-up is counted before the slot is empty: the hub's end, which finds no
    /// process there, waits for it ([`crate::Hub::shutdown`]).  Called under the row's lock only.
    fn follow_row(
        &self,
        row: &life::Row,
        arriving: Option<(&Arc<Session>, u64)>,
    ) -> (bool, Option<Leaving>) {
        let mut slot = lock(&self.slot);
        let moving = slot_after(
            life::process(&row.life),
            slot.as_ref().map(|s| s.epoch),
            arriving.map(|a| a.1),
        );
        if moving == SlotMove::Keep {
            return (false, None);
        }
        let counted = slot.is_some().then(|| {
            self.leaving.send_modify(|n| *n += 1);
            (
                self.front().map(|f| f.agent_hub().cleaning()),
                Counted(self.leaving.clone()),
            )
        });
        let old = match moving {
            SlotMove::Put => std::mem::replace(
                &mut *slot,
                arriving.map(|(process, epoch)| Slot {
                    epoch,
                    process: process.clone(),
                }),
            ),
            _ => slot.take(),
        };
        let leaving = old.zip(counted).map(|(old, (hub, cell))| Leaving {
            process: old.process,
            _hub: hub,
            _cell: cell,
        });
        if leaving.is_some()
            && let Some(f) = self.front()
        {
            super::talk::ended(f.editors(), &self.id);
        }
        (true, leaving)
    }

    /// What STEP decided, done: by the process it went through, else by the cell.  Returns what the caller does (a
    /// launch, a join, an end), and the process the step took out of the slot, whose clean-up is the caller's
    /// ([`SessionCell::clean_up`]).
    pub(super) fn performed(self: &Arc<Self>, step: Step) -> (Vec<life::Effect>, Option<Leaving>) {
        let Step {
            mut out,
            on,
            leaving,
        } = step;
        let (arms, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut out.life)
            .into_iter()
            .partition(|e| matches!(e, life::Effect::Arm { .. }));
        match on {
            Some(s) => {
                out.life = arms;
                s.perform(out);
            }
            None => {
                for e in arms {
                    if let life::Effect::Arm { at, timer } = e {
                        self.arm(at, timer);
                    }
                }
                self.perform_alone(out.fx);
            }
        }
        self.changed();
        (rest, leaving)
    }

    /// What the core decided while no process serves the session: what it keeps, and what it drops.  It starts and
    /// cancels nothing here; an effect that needs a process is a fault of the transition.
    fn perform_alone(self: &Arc<Self>, fx: Vec<TurnEffect>) {
        for e in fx {
            match e {
                TurnEffect::Persist if self.front().is_some() => {
                    let me = self.clone();
                    crate::clock::spawn("session:persist", async move { me.commit(None).await });
                }
                TurnEffect::Discard(items) => self.put_back(items),
                // held with no process to take its boundary: the editors still learn that the wheel is theirs
                TurnEffect::WheelHeld => {
                    let Some(front) = self.front() else { continue };
                    front.editors().broadcast(
                        "agent-wheel",
                        json!(AgentWheel {
                            id: self.id.clone(),
                            state: WheelState::Held,
                        }),
                    );
                }
                TurnEffect::Withdraw { card } => {
                    let Some(front) = self.front() else { continue };
                    let (w, sid) = (front.writer().clone(), self.id.clone());
                    crate::clock::spawn("session:card-withdraw", async move {
                        super::withdraw_cards(&w, &sid, vec![card]).await;
                    });
                }
                e @ (TurnEffect::StartTurn { .. }
                | TurnEffect::CancelTurn
                | TurnEffect::ArmStopDeadline { .. }
                | TurnEffect::PutBack { .. }) => {
                    tracing::error!(sid = self.id, ?e, "an effect with no process to do it");
                }
                _ => {}
            }
        }
    }

    /// The prompts an end discarded that the store gave the session: they wait in the store again, for its next
    /// session.
    fn put_back(&self, items: Vec<Queued>) {
        let Some(front) = self.front() else { return };
        let w = front.writer().clone();
        crate::clock::spawn("session:put-back", async move {
            super::super::deliver::put_back(&w, &items).await;
        });
    }

    /// The row written (write-ahead: what the step decided leaves the hub after it lands); with WAKE, that job's
    /// `wake` row gone in the same transaction, since the row holds its prompt now ([`store::write`]).
    pub async fn commit(&self, wake: Option<&str>) {
        if let Some(p) = self.process() {
            return p.commit_wake(wake).await;
        }
        let Some(db) = self.front().and_then(|f| f.agent_hub().db().cloned()) else {
            return;
        };
        let row = self.sealed();
        match store::write(&db, &self.id, &row, wake).await {
            Ok(true) => {}
            Ok(false) => tracing::debug!(sid = self.id, rev = row.rev, "a newer row is kept"),
            Err(e) => tracing::warn!(sid = self.id, "the session's row not kept: {e}"),
        }
    }

    /// The hub's entries that the messages of this session told.
    pub fn told_entries(&self) -> Vec<u64> {
        lock(&self.core).queue().told()
    }

    /// Whether the session took the message that its sender knows by REQUEST (it ran, or it waits in the queue).
    pub fn took(&self, request: &str) -> bool {
        lock(&self.core).queue().took(request)
    }

    /// Does the session hold the prompt the hub keyed KEY: in its row's queue, or with the process serving it
    /// ([`Session::holds_key`])?
    pub fn holds_key(&self, key: &str) -> bool {
        if lock(&self.core).queue().has_key(key) {
            return true;
        }
        self.process().is_some_and(|p| p.holds_key(key))
    }

    /// ITEM to the session: the one door every prompt goes through (the wire's `agents/send`, the hub's own, a peer's,
    /// a manager's, a test's), as [`life::Event::Prompt`].  A process that runs takes it (a turn when idle, else queued
    /// or steered as its profile's mode says); with none, the row keeps it and the session is resumed for it, the row
    /// written before the launch.  With IF_FREE only a free session takes it (false otherwise, nothing changed).  Err:
    /// the session has ended, or it exited and the prompt is not the user's.  The write and the launch go on in a task
    /// of their own ([`SessionCell::send`] waits for them).
    pub fn prompt(self: &Arc<Self>, item: Queued, if_free: bool) -> Result<bool, Error> {
        let Taken::Yes { fx } = self.take(item, if_free)? else {
            return Ok(false);
        };
        let me = self.clone();
        crate::clock::spawn("session:prompt", async move {
            me.commit(None).await;
            me.launch(&fx);
        });
        Ok(true)
    }

    /// [`SessionCell::prompt`], waiting for what it asks: the row written, then the launch it started (its failure
    /// the caller's), or the one under way joined.
    pub async fn send(
        self: &Arc<Self>,
        front: &dyn Host,
        item: Queued,
        if_free: bool,
    ) -> Result<bool, Error> {
        // watched before the step, so the install it may wait for is never missed
        let watch = self.watch();
        let Taken::Yes { fx } = self.take(item, if_free)? else {
            return Ok(false);
        };
        self.commit(None).await;
        for e in fx {
            match e {
                life::Effect::Launch { epoch, .. } => {
                    if let Err(e) = self.run_launch(front, epoch).await {
                        return Err(internal(format!(
                            "session {} cannot be resumed: {}",
                            self.id, e.message
                        )));
                    }
                }
                life::Effect::Join { epoch } => {
                    join(self, epoch, watch).await?;
                    break;
                }
                _ => {}
            }
        }
        Ok(true)
    }

    /// ITEM applied as [`life::Event::Prompt`] by the session's one writer: through the process serving it, else on
    /// the row.  Refused (Err), not taken (`IF_FREE` and not free), or taken, with what it asks.
    fn take(self: &Arc<Self>, item: Queued, if_free: bool) -> Result<Taken, Error> {
        // the same message again (the sender did not hear the answer): it was taken, and nothing is done for it
        if item
            .request
            .as_deref()
            .is_some_and(|r| lock(&self.core).queue().took(r))
        {
            return Ok(Taken::Yes { fx: Vec::new() });
        }
        let fx = self.apply(life::Event::Prompt { item, if_free });
        let refused = fx.iter().find_map(|e| match e {
            life::Effect::Refused(r) => Some(*r),
            _ => None,
        });
        match refused {
            Some(life::Refusal::NotFree) => Ok(Taken::No),
            Some(life::Refusal::Ended) => Err(invalid("id", "the session has ended")),
            Some(life::Refusal::Exited) => Err(invalid("id", "the session has exited")),
            None => Ok(Taken::Yes { fx }),
        }
    }

    /// EV from a door (a send, a wake, a resume) applied and the row written (with WAKE's row gone in the same
    /// transaction), then what it asks: the launch it started, or a wait for the one under way.  The process serving
    /// the session after, if one does (none: the prompt waits in the row, as a wake to an exited session does).
    pub async fn door(
        self: &Arc<Self>,
        front: &dyn Host,
        ev: life::Event,
        wake: Option<&str>,
    ) -> Result<Option<Arc<Session>>, Error> {
        // watched before the step, so the install it may wait for is never missed
        let watch = self.watch();
        let fx = self.apply(ev);
        self.commit(wake).await;
        self.follow(front, fx, watch).await
    }

    /// A job's result at the door ([`life::Event::Wake`] as EV, keyed KEY, of JOB), and what became of it: read right
    /// after the step, before the writes and the waits.
    pub async fn woken(
        self: &Arc<Self>,
        front: &dyn Host,
        ev: life::Event,
        job: &str,
        key: &str,
    ) -> Result<Woke, Error> {
        // one that waits in the queue goes to the row's step, which launches a closed session for it: a prompt taken
        // back after its entry was written stands in the transcript too.  Else, with no process there is no transcript
        // read in: the one on disk says whether the session had the wake (one that cannot be read: the row stays)
        let queued = lock(&self.core).queue().has_key(key);
        let had = !queued
            && match self.process() {
                Some(p) => p.holds_key(key),
                None => crate::wake::transcript_holds(front, &self.id, job)
                    .await
                    .map_err(|e| internal(format!("the transcript cannot be read: {e}")))?,
            };
        if had {
            self.commit(Some(job)).await;
            return Ok(Woke::HeldAlready);
        }
        let watch = self.watch();
        let fx = self.apply(ev);
        let woke = self.became(key);
        // the job's `wake` row goes only when the wake was taken: one that no core took stays, and is delivered again
        // only at a gap in the job events or when the hub starts again.  An ended session takes nothing any more
        let lost =
            matches!(&woke, Woke::Ignored { life } if !matches!(life, life::Life::Ended { .. }));
        self.commit((!lost).then_some(job)).await;
        self.follow(front, fx, watch).await?;
        Ok(woke)
    }

    /// Where the prompt keyed KEY, which the session did not hold before the step, is now.
    fn became(&self, key: &str) -> Woke {
        let life = self.life();
        let (queued, sending, turn, status, holds) = {
            let core = lock(&self.core);
            (
                core.queue().has_key(key),
                core.carries(key),
                core.turn(),
                core.status(),
                core.holds(),
            )
        };
        if queued {
            Woke::Queued {
                status,
                holds,
                life,
            }
        } else if sending || self.holds_key(key) {
            Woke::Started { turn }
        } else {
            Woke::Ignored { life }
        }
    }

    /// What FX asks after a door's step, the row written: the launch it started, or a wait for the one under way.
    async fn follow(
        self: &Arc<Self>,
        front: &dyn Host,
        fx: Vec<life::Effect>,
        watch: tokio::sync::watch::Receiver<u64>,
    ) -> Result<Option<Arc<Session>>, Error> {
        for e in fx {
            match e {
                life::Effect::Launch { epoch, .. } => {
                    if let Err(e) = self.run_launch(front, epoch).await {
                        return Err(internal(format!(
                            "session {} cannot be resumed: {}",
                            self.id, e.message
                        )));
                    }
                    return Ok(self.process());
                }
                life::Effect::Join { epoch } => return join(self, epoch, watch).await.map(Some),
                life::Effect::Refused(_) => return Err(invalid("id", "the session has ended")),
                _ => {}
            }
        }
        Ok(self.process())
    }

    /// The launch FX asks for (a retry, a relaunch after an exit), in a task of its own, as a boxed `Send` future (the
    /// reader task asks for it, and a launch spawns a reader task).
    pub(super) fn launch(self: &Arc<Self>, fx: &[life::Effect]) {
        let Some(epoch) = life::launch_epoch(fx) else {
            return;
        };
        let me = self.clone();
        let go: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
            Box::pin(async move {
                let Some(front) = me.front() else { return };
                if let Err(e) = me.run_launch(&*front, epoch).await {
                    tracing::warn!(sid = me.id, "session not resumed: {}", e.message);
                }
            });
        crate::clock::spawn("session:launch-again", go);
    }

    /// TIMER is due at AT: once it is, the event it stands for, if the row still waits on that timer at AT.
    pub(super) fn arm(self: &Arc<Self>, at: life::Stamp, timer: life::Timer) {
        let me = self.clone();
        crate::clock::spawn("session:timer", async move {
            crate::clock::sleep(Duration::from_millis(at.saturating_sub(now_ms()))).await;
            let life = me.life();
            match timer {
                life::Timer::CloseIdle { .. } => {
                    // a job still runs; the transition checks the idle (no turn since, nothing held)
                    if matches!(life, life::Life::Live { .. })
                        && let Some(p) = me.process()
                        && p.has_jobs()
                    {
                        p.close_due(timer).await;
                    }
                }
                life::Timer::DetachDue => {
                    if matches!(life, life::Life::Detached { deadline, .. } if deadline == at) {
                        me.apply(life::Event::Due(timer));
                        me.commit(None).await;
                    }
                }
                life::Timer::Retry => {
                    if matches!(life, life::Life::Resuming { retry_at: Some(r), .. } if r == at) {
                        let fx = me.apply(life::Event::Due(timer));
                        me.commit(None).await;
                        me.launch(&fx);
                    }
                }
            }
        });
    }

    /// The session ends by EV (a stop, a kill), its process going as GOING: the row a tombstone, and the cleanup lists
    /// run.  One that does not end by it (a Stop of a running turn) is left to its core.
    pub async fn end_by(self: &Arc<Self>, ev: life::Event, going: Going) {
        self.leave(ev, By::Door, going).await;
    }

    /// EV, which may take the process out of the slot (an end, a close, a swap), applied and its clean-up run.
    pub(super) async fn leave(
        self: &Arc<Self>,
        ev: life::Event,
        by: By<'_>,
        going: Going,
    ) -> Vec<life::Effect> {
        let done = self.step(ev, by);
        let (fx, leaving) = self.performed(done);
        // the clean-up of a process that left writes the row itself
        if leaving.is_none() {
            self.commit(None).await;
        }
        self.clean_up(&fx, leaving, going).await;
        fx
    }

    /// The lists FX names, once the row has landed: the lists of the process that left (LEAVING), else (no process was
    /// in the slot) the session's own.
    pub(super) async fn clean_up(
        self: &Arc<Self>,
        fx: &[life::Effect],
        leaving: Option<Leaving>,
        going: Going,
    ) {
        if let Some(leaving) = leaving {
            return leaving.clean_up(fx, going).await;
        }
        let end = fx.iter().find_map(|e| match e {
            life::Effect::SessionEnd(reason) => Some(reason.clone()),
            _ => None,
        });
        if let Some(reason) = end {
            self.session_end(&reason).await;
        }
        self.changed();
    }

    /// What is bound to a session with no process, gone: it ended for REASON, its cell leaves the hub's table.
    async fn session_end(self: &Arc<Self>, reason: &life::EndReason) {
        // the editors' last snapshot of it says why it ended (no process: no entries, so no change number)
        if let Some(front) = self.front()
            && let Some(snap) = self.snapshot()
        {
            front
                .editors()
                .broadcast_agent(&self.id, json!({"id": self.id, "seq": 0, "session": snap}));
        }
        self.end_bound(reason, self.role()).await;
    }

    /// What is bound to the session of ROLE, gone: it ended for REASON.  The one list, for a session with a process
    /// ([`Leaving::clean_up`]) and without; its cell leaves the hub's table, its row stays the tombstone.
    pub(super) async fn end_bound(self: &Arc<Self>, reason: &life::EndReason, role: Role) {
        tracing::info!(sid = self.id, ?reason, "session ended");
        let Some(front) = self.front() else { return };
        let hub = front.agent_hub();
        hub.identities.free(&self.id);
        // its copies for undo may go when the cap needs room
        front.timelines().session_finished(&self.id);
        front
            .budgets()
            .unenroll(&crate::runner::scope_of(role, &self.id));
        front.pair().hold(&self.id, false);
        if let Some(db) = hub.db()
            && let Err(e) = store::end_rows(db, &self.id).await
        {
            tracing::warn!(sid = self.id, "an ended session's rows not removed: {e}");
        }
        super::resume::retire_grants(&front.writer().db, &self.id).await;
        front.say().stopped(&self.id);
        // the session's socket closes here and nowhere else
        annall::done(front.mcp().close(&self.id).await, "session");
        hub.drop_cell(self);
        hub.list.changed([self.id.clone()]);
        // after the cell left the table: a hold that is made from now on finds no session, and is not kept. A newer cell of
        // the session keeps its hold
        if hub.find_cell(&self.id).is_err() {
            front.projects().release(&self.id);
        }
        // the workers it started end with it: the one path of every manager that is gone (`end_orphan_workers`)
        for (worker, why) in
            stjorn::manager::end_orphan_workers(&*front, stjorn::manager::Gone::Session(&self.id))
                .await
        {
            tracing::info!(worker, ?why, "a worker ended with its manager");
        }
    }

    /// Its role, as `asession` records it.
    pub fn role(&self) -> Role {
        lock(&self.rec)
            .as_ref()
            .and_then(|r| serde_json::from_value(json!(r.3)).ok())
            .unwrap_or(Role::Chat)
    }

    /// When it started (none: no record read back).
    pub fn started(&self) -> f64 {
        lock(&self.rec).as_ref().map_or(0.0, |r| r.9)
    }

    /// What an editor mirrors of a session with no process, from its record and its row (none: no record).
    pub fn snapshot(&self) -> Option<Snapshot> {
        let row = self.row();
        let rec = lock(&self.rec).clone()?;
        // the jobs it started that run now, from the exec registry: the one derivation of what it waits on
        let jobs = self
            .front()
            .map(|f| running_ids(f.jobs(), &self.id))
            .unwrap_or_default();
        let status = life::status_of(&row, &lock(&self.core), !jobs.is_empty());
        let exit = life::exit_of(&row.life);
        // the holds as the row keeps them (what a restart brings back is in the row before the process is): the user's
        // wheel and the queue's hold read as the process's snapshot reads them (`TurnCore::paused`), so a restarted held
        // session is held in its first answer
        let wheel = row
            .holds
            .iter()
            .any(|h| matches!(h, life::Hold::Wheel { .. }));
        let paused = if row.turn == life::TurnMark::Idle {
            !row.holds.is_empty()
        } else {
            row.holds.iter().any(|h| match h {
                life::Hold::Held { .. } | life::Hold::Error { .. } => true,
                life::Hold::Pausing { .. } => row.turn == life::TurnMark::Cancelling,
                life::Hold::Wheel { .. } => false,
            })
        };
        serde_json::from_value(json!({
            "id": self.id,
            "name": rec.1,
            "profile": rec.2,
            "role": self.role(),
            "cwd": rec.4,
            "task": rec.5,
            "job": rec.6,
            "parent": rec.8,
            "status": status,
            "waiting-on": (status == SessionStatus::Waiting).then(|| jobs.join(",")),
            "queue": row.queue.texts(),
            "paused": (paused || wheel).then_some(true),
            "held_by": wheel.then_some("user"),
            "exit": exit.map(life::AgentExit::status),
            // a resume that failed for good says why where an exit says its stderr
            "stderr": match &row.life {
                life::Life::LaunchFailed { why: life::LaunchFail::ProfileGone { name }, .. } => {
                    Some(format!("no agent profile {name:?}"))
                }
                life::Life::LaunchFailed {
                    why: life::LaunchFail::Refused { why } | life::LaunchFail::CopyGone { why },
                    ..
                } => Some(why.clone()),
                _ => exit.map(|e| e.stderr_tail.clone()).filter(|s| !s.is_empty()),
            },
            "since": row.since as f64 / 1000.0,
            "ended": life::ended_of(&row.life),
            "closed": life::closed_of(&row.life),
        }))
        .ok()
    }
}

/// The process in the slot, with the epoch of its launch (kept here, so that no `State` is locked to compare it).
struct Slot {
    epoch: u64,
    process: Arc<Session>,
}

/// Proof that a step of the session's life comes from [`SessionCell::step`], which alone can make it: only there does
/// an event that can change the life reach a process's `State` ([`State::life_step`]).
pub(super) struct ByCell(());

/// Whose event a step applies.
pub(super) enum By<'a> {
    /// The user's or the hub's: it goes through the process in the slot, whatever handle the caller holds.
    Door,
    /// What this process did or asks of itself: it changes nothing once the row runs a newer one.
    Process(&'a Arc<Session>),
    /// The launch of `epoch` lands: `process` takes the slot if the row takes the launch.  `told` goes first in its
    /// queue, held when `hold` ([`life::Event::Told`]).
    Landing {
        process: &'a Arc<Session>,
        epoch: u64,
        told: Option<Box<Queued>>,
        hold: bool,
    },
}

/// What [`SessionCell::step`] decided, not yet done ([`SessionCell::performed`]).
#[derive(Default)]
pub(super) struct Step {
    pub(super) out: Stepped,
    on: Option<Arc<Session>>,
    leaving: Option<Leaving>,
}

/// What the slot does after a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlotMove {
    Keep,
    /// The process of the launch that landed goes in.
    Put,
    /// The one in it leaves.
    Take,
}

/// The one rule of the slot: it holds the process of launch E exactly while the row is `Live{E}`.  RUNNING is the
/// row's, HELD the slot's, ARRIVING the epoch of a launch that lands.
pub(super) fn slot_after(
    running: Option<u64>,
    held: Option<u64>,
    arriving: Option<u64>,
) -> SlotMove {
    if arriving.is_some() && arriving == running {
        SlotMove::Put
    } else if held.is_some() && held != running {
        SlotMove::Take
    } else {
        SlotMove::Keep
    }
}

/// A process that left the slot, until its clean-up has ended: the hub's end and the session's next launch wait for it.
#[must_use]
pub(super) struct Leaving {
    pub(super) process: Arc<Session>,
    _hub: Option<crate::Cleaning>,
    _cell: Counted,
}

/// One clean-up of this cell's under way, until dropped.
struct Counted(tokio::sync::watch::Sender<usize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// What the row's writer decided with no process, as a [`Stepped`]: the core's effects, and the rest for the caller.
/// The core's refusals reach the door as the row's.
fn alone(fx: Vec<life::Effect>) -> Stepped {
    let mut out = Stepped::default();
    for e in fx {
        match e {
            life::Effect::Refused(r) => {
                out.fx.push(match r {
                    life::Refusal::NotFree => TurnEffect::NotFree,
                    _ => TurnEffect::Exited,
                });
                out.life.push(life::Effect::Refused(r));
            }
            life::Effect::Turn(t) => {
                match t {
                    TurnEffect::NotFree => {
                        out.life.push(life::Effect::Refused(life::Refusal::NotFree))
                    }
                    TurnEffect::Exited => {
                        out.life.push(life::Effect::Refused(life::Refusal::Exited))
                    }
                    _ => {}
                }
                out.fx.push(t);
            }
            e => out.life.push(e),
        }
    }
    out
}

/// A process's `State` locked with its cell's row, in the lock order (the row first): what a step of the process's turn
/// holds.  It reads as the `State`.  It takes turn events only: none of them changes the session's life.
pub(super) struct Locked<'a> {
    row: MutexGuard<'a, life::Row>,
    st: MutexGuard<'a, State>,
}

impl std::ops::Deref for Locked<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.st
    }
}

impl std::ops::DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.st
    }
}

impl Locked<'_> {
    /// EV through the turn core ([`State::turn_step`]).
    pub(super) fn turn_step(&mut self, ev: TurnEvent) -> Stepped {
        let row = &mut *self.row;
        self.st.turn_step(row, ev)
    }

    /// EV, this process's own doing, through the session's one writer ([`State::proc_step`]).
    pub(super) fn proc_step(&mut self, ev: TurnEvent) -> Stepped {
        let row = &mut *self.row;
        self.st.proc_step(row, ev)
    }
}

impl Session {
    /// This process's `State` with its cell's row, both locked (the row first).
    pub(super) fn locked(&self) -> Locked<'_> {
        // lock order: the cell's row, then the process's State
        let row = self.cell.lock_row();
        let st = lock(&self.state);
        Locked { row, st }
    }

    /// The session's cell.
    pub fn cell(&self) -> &Arc<SessionCell> {
        &self.cell
    }
}
