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
//! Lock order: the hub's table, then the cell (its row, then its process slot), then the process's `State`; no
//! `.await` while any is held.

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
    /// The process serving the session now (none: none was launched since the hub started, or it is gone).
    process: Mutex<Option<Arc<Session>>>,
    /// The hub, for what the cell does on its own: a timer, a launch, its end (none until the front is bound).
    host: Arc<crate::host::HubCell>,
    /// What `asession` records of the session (name, profile, role, folder …): a processless cell's snapshot.
    rec: Mutex<Option<Row>>,
    /// The turns the core started for a cell no process served (a launch landed and was not installed yet): the core
    /// counts them as running, so the install starts them ([`SessionCell::install`]).  Last in the lock order.
    unstarted: Mutex<Vec<TurnEffect>>,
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
            process: Mutex::new(None),
            host,
            rec: Mutex::new(None),
            unstarted: Mutex::new(Vec::new()),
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
        let before = (row.turn, row.holds.clone(), row.queue.clone());
        row.keep(&core);
        if (row.turn, &row.holds, &row.queue) != (before.0, &before.1, &before.2) {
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

    /// The process serving the session now.
    pub fn process(&self) -> Option<Arc<Session>> {
        lock(&self.process).clone()
    }

    /// The process serving the session: now, or once the launch under way installs it (a restart's resume).  An error
    /// when the session has no launch under way (closed, exited, ended).
    pub async fn serving(self: &Arc<Self>) -> Result<Arc<Session>, Error> {
        // watched before the look, so the install is never missed
        let watch = self.watch();
        super::resume::join(self, 0, watch).await
    }

    /// S serves the session from now on, unless a newer launch of it does (a launch of an older epoch that lands late
    /// is not the session's): false then.
    pub fn install(&self, s: Arc<Session>) -> bool {
        {
            let mut slot = lock(&self.process);
            if let Some(o) = slot.as_ref()
                && o.epoch() > s.epoch()
            {
                tracing::warn!(
                    sid = self.id,
                    kept = o.epoch(),
                    late = s.epoch(),
                    "a late launch is not installed"
                );
                return false;
            }
            *slot = Some(s.clone());
        }
        // a turn the core started while no process served the cell starts now
        s.start_unstarted();
        self.changed();
        true
    }

    /// S serves the session no more (a newer process in the slot stays): its `ProcessGone`, or the session's end.
    pub fn uninstall(&self, s: &Arc<Session>) {
        let gone = {
            let mut slot = lock(&self.process);
            let mine = slot.as_ref().is_some_and(|o| Arc::ptr_eq(o, s));
            if mine {
                *slot = None;
            }
            mine
        };
        if gone {
            self.changed();
        }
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

    /// EV applied to the row by its one writer ([`life::transition`]): through the process serving it, else here, on the
    /// same core (with no process nothing starts on it, what reaches it waits in its queue).  The timers it
    /// arms are the cell's; the rest (a launch, a join, an end) returned for the caller, who writes the row first
    /// ([`SessionCell::commit`]).  A keyed wake the session holds already is not taken twice.
    pub fn apply(self: &Arc<Self>, ev: life::Event) -> Vec<life::Effect> {
        if let Some(p) = self.process() {
            return p.apply(ev);
        }
        let policy = self.policy();
        let fx = {
            let mut row = self.lock_row();
            life::transition(&mut row, &mut lock(&self.core), ev, now_ms(), &policy)
        };
        self.changed();
        let mut rest = Vec::new();
        for e in fx {
            match e {
                life::Effect::Arm { at, timer } => self.arm(at, timer),
                life::Effect::Turn(TurnEffect::Discard(items)) => self.put_back(items),
                // with no process there is nothing to act on; a refusal of the core reaches the door as the row's
                life::Effect::Turn(TurnEffect::NotFree) => {
                    rest.push(life::Effect::Refused(life::Refusal::NotFree));
                }
                life::Effect::Turn(TurnEffect::Exited) => {
                    rest.push(life::Effect::Refused(life::Refusal::Exited));
                }
                // a turn the core started: it counts it as running, so it is kept for the process that installs
                life::Effect::Turn(e @ TurnEffect::StartTurn { .. }) => {
                    lock(&self.unstarted).push(e);
                }
                life::Effect::Turn(_) => {}
                e => rest.push(e),
            }
        }
        rest
    }

    /// The turns the core started while no process served the cell, taken once ([`SessionCell::install`] starts them).
    pub(super) fn take_unstarted(&self) -> Vec<TurnEffect> {
        std::mem::take(&mut *lock(&self.unstarted))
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
        if let Some(p) = self.process() {
            return p.end_by(ev, going).await;
        }
        let fx = self.apply(ev);
        self.commit(None).await;
        self.clean_up(&fx, going).await;
    }

    /// The lists FX names, once the row has landed: the process's ([`Session::clean_up`]), else (no process ran
    /// since the hub started) the session's own.
    pub(super) async fn clean_up(self: &Arc<Self>, fx: &[life::Effect], going: Going) {
        if let Some(p) = self.process() {
            return p.clean_up(fx, going).await;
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
    /// ([`Session::clean_up`]) and without; its cell leaves the hub's table, its row stays the tombstone.
    pub(super) async fn end_bound(self: &Arc<Self>, reason: &life::EndReason, role: Role) {
        tracing::info!(sid = self.id, ?reason, "session ended");
        let Some(front) = self.front() else { return };
        let hub = front.agent_hub();
        hub.identities.free(&self.id);
        front.matrix().drop_delegation(&self.id);
        front
            .budgets()
            .unenroll(&crate::runner::scope_of(role, &self.id));
        front.pair().hold(&self.id, false);
        if let Some(db) = hub.db()
            && let Err(e) = store::end_rows(db, &self.id).await
        {
            tracing::warn!(sid = self.id, "an ended session's rows not removed: {e}");
        }
        front.say().stopped(&self.id);
        // the session's socket closes here and nowhere else
        annall::done(front.mcp().close(&self.id).await, "session");
        hub.drop_cell(self);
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
                life::Life::LaunchFailed { why: life::LaunchFail::Refused { why }, .. } => Some(why.clone()),
                _ => exit.map(|e| e.stderr_tail.clone()).filter(|s| !s.is_empty()),
            },
            "since": row.since as f64 / 1000.0,
            "ended": life::ended_of(&row.life),
            "closed": life::closed_of(&row.life),
        }))
        .ok()
    }
}

/// A process's `State` locked with its cell's row, in the lock order (the row first): what a step of the session's
/// life holds.  It reads as the `State`.
pub(super) struct Locked<'a> {
    pub(super) row: MutexGuard<'a, life::Row>,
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

    /// EV through the session's one writer ([`State::life_step`]).
    pub(super) fn life_step(&mut self, ev: life::Event) -> Stepped {
        let row = &mut *self.row;
        self.st.life_step(row, ev)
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
