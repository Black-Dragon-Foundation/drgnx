//! The local engine's one state (design `docs/specs/drgnx/2026-12-15-hrafn-engine-state.md`).
//!
//! One owner holds the state of the engine as one value, [`EngineState`], and publishes it as a versioned [`Snapshot`] on
//! a `watch`. [`Core::transition`] is the only code that changes it: a plain function of one event, with no I/O and no
//! await. The [`EngineOwner`] runs the effects that a transition asks for (reading the machine, resolving the plan and
//! starting the pool, a one-shot deadline, the stop of a pool) one event at a time, on one `Ordered` owner.
//!
//! - Nothing failed is kept. A `Waiting` state names its [`WaitEnd`]: the events that end it, and for a cause that no
//!   event can show (a driver that was busy for a moment) one bounded recheck.
//! - A reader never reads a shared field. [`Snapshot::access`] gives each query its own [`Access`], a value, so two
//!   queries at the same time hold their own reasons.
//! - The machine (GPUs and drivers) is read again on a device event, never once for the hub's life.
//!
//! The one timer is allowed by `AGENTS.md` ("Events, not timers"): a failed listing has no event that says "the driver
//! is free now", so a `Waiting` state with a recheck arms one one-shot deadline (30 s, then 5 min, then none), and a
//! reader's `Ask` re-resolves when the last failure is older than [`ASK_GAP`] (a check at ask time, not a timer).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stund::Instant;
use tokio::sync::watch;
use urdr::graph::search::BoxFuture;

use super::engine_pick::{
    EngineDevice, Machine, WaitCause, bulk_hold, power_moves_plan, question_on_battery,
};
use super::engine_pool::EnginePool;
use super::engine_setup::EngineSettings;

/// The owner's receiver of snapshots, as a project follows it.
pub type EngineView = watch::Receiver<Arc<Snapshot<Arc<EnginePool>>>>;

/// What a reader wants the engine for. A question is one query; bulk work is tier 2, history and any background embed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Question,
    Bulk,
}

/// The first recheck after a failed listing, and the second. A third failure arms none.
pub const RECHECK: [Duration; 2] = [Duration::from_secs(30), Duration::from_secs(300)];

/// An `Ask` re-resolves a `Waiting` state with a recheck only when the last failure is older than this.
pub const ASK_GAP: Duration = Duration::from_secs(5);

/// The events that end a wait, as a small set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventSet(u8);

impl EventSet {
    pub const SETTINGS: EventSet = EventSet(1);
    pub const INSTALL: EventSet = EventSet(2);
    pub const POWER: EventSet = EventSet(4);
    pub const DEVICES: EventSet = EventSet(8);

    pub const fn or(self, other: EventSet) -> EventSet {
        EventSet(self.0 | other.0)
    }

    pub const fn has(self, other: EventSet) -> bool {
        self.0 & other.0 == other.0
    }
}

/// What ends a wait: the events that do, and whether the owner may look again with no event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitEnd {
    pub events: EventSet,
    pub recheck: bool,
}

/// Why the engine waits: the type that the code decides on, and the words that the status and an answer say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitWhy {
    pub cause: WaitCause,
    pub text: String,
}

impl WaitWhy {
    /// What ends this wait. Any change of the settings re-plans, so it ends every wait.
    pub fn ends(&self) -> WaitEnd {
        let settings = EventSet::SETTINGS;
        let (events, recheck) = match self.cause {
            WaitCause::Listing => (settings.or(EventSet::INSTALL).or(EventSet::DEVICES), true),
            WaitCause::Vendor => (settings.or(EventSet::DEVICES), true),
            WaitCause::OnBattery => (settings.or(EventSet::POWER), false),
            WaitCause::AssetMissing => (settings.or(EventSet::INSTALL), false),
            WaitCause::NoGpuChoice | WaitCause::PackOnly => (settings.or(EventSet::DEVICES), false),
        };
        WaitEnd { events, recheck }
    }
}

/// Why there is no engine to wait for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OffWhy {
    /// The user has not consented to the engine's download.
    NoConsent,
    /// The engine's model or its program is not installed.
    NotInstalled,
}

impl OffWhy {
    pub fn text(self) -> &'static str {
        "the engine is not installed"
    }
}

/// What the engine's resolve found.
#[derive(Clone, Debug)]
pub enum Outcome<P> {
    /// A pool runs on DEVICES.
    Ready { pool: P, devices: String },
    /// It waits, and why.
    Wait(WaitWhy),
    /// It cannot run until the user chooses (no usable GPU, a pack).
    Refused(WaitWhy),
    /// There is nothing to resolve.
    Off(OffWhy),
}

/// What the owner's resolve is given, and what changes it. Equal inputs are no event.
#[derive(Clone, Debug)]
pub struct Inputs {
    /// The user consented to the engine's download.
    pub consented: bool,
    pub settings: EngineSettings,
    pub on_battery: bool,
    /// The install row's version and the assets it names; none: the engine is not installed.
    pub install: Option<InstallView>,
}

/// The engine's install row as the owner sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallView {
    pub version: String,
    pub assets: Vec<String>,
}

impl PartialEq for Inputs {
    fn eq(&self, other: &Inputs) -> bool {
        self.consented == other.consented
            // where the power moves no plan it is no new resolve
            && (self.on_battery == other.on_battery || !power_moves_plan(&self.settings.cfg))
            && self.install == other.install
            && self.settings.key() == other.settings.key()
    }
}

/// A pool of engines, as the owner needs it.
pub trait Pool: Clone + Send + Sync + 'static {
    /// Whether OTHER is this very pool.
    fn same(&self, other: &Self) -> bool;
    /// Its engines that are kept warm start now; one that is up stays as it is.
    fn warm(&self);
    /// Its engines end after their idle time, also the ones that are kept warm, until [`Pool::warm`].
    fn rest(&self);
    /// The pool's processes end.
    fn stop(self) -> BoxFuture<'static, ()>;
}

impl Pool for Arc<EnginePool> {
    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(self, other)
    }

    fn warm(&self) {
        EnginePool::warm(self);
    }

    fn rest(&self) {
        EnginePool::rest(self);
    }

    fn stop(self) -> BoxFuture<'static, ()> {
        Box::pin(async move { EnginePool::stop(&self).await })
    }
}

/// The engine's state: one value, each state with its data and its reason.
#[derive(Clone, Debug)]
pub enum EngineState<P> {
    /// No engine to run, and why.
    Off { why: OffWhy },
    /// A resolve runs. SERVING is the pool that answers meanwhile, with its device set.
    Resolving {
        generation: u64,
        serving: Option<(String, P)>,
    },
    /// A pool runs on DEVICES.
    Ready { pool: P, devices: String },
    /// It waits for what WHY names; ENDS says which events end it.
    Waiting { why: WaitWhy, ends: WaitEnd },
    /// It cannot run until the user chooses.
    Refused { why: WaitWhy },
    /// The hub ended: nothing runs and nothing changes.
    Stopped,
}

impl<P: Pool> PartialEq for EngineState<P> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (EngineState::Off { why: a }, EngineState::Off { why: b }) => a == b,
            (
                EngineState::Resolving {
                    generation: a,
                    serving: sa,
                },
                EngineState::Resolving {
                    generation: b,
                    serving: sb,
                },
            ) => {
                a == b
                    && match (sa, sb) {
                        (Some((da, pa)), Some((db, pb))) => da == db && pa.same(pb),
                        (None, None) => true,
                        _ => false,
                    }
            }
            (
                EngineState::Ready {
                    pool: a,
                    devices: da,
                },
                EngineState::Ready {
                    pool: b,
                    devices: db,
                },
            ) => da == db && a.same(b),
            (
                EngineState::Waiting { why: a, ends: ea },
                EngineState::Waiting { why: b, ends: eb },
            ) => a == b && ea == eb,
            (EngineState::Refused { why: a }, EngineState::Refused { why: b }) => a == b,
            (EngineState::Stopped, EngineState::Stopped) => true,
            _ => false,
        }
    }
}

/// One published value of the owner: versioned, immutable.
#[derive(Clone, Debug)]
pub struct Snapshot<P> {
    /// Moves with every change of the state or the machine.
    pub version: u64,
    /// The machine's GPUs and drivers as last read; none before the first read.
    pub machine: Option<Arc<Machine>>,
    pub state: EngineState<P>,
    /// The usable GPUs beyond the chosen one at the last resolve (the one-time notice offers them).
    pub extra: Vec<EngineDevice>,
    /// Why bulk work waits while a pool serves: the host is on battery and `search.battery-gpu` is `pause`. A question
    /// still uses the pool (decision 6); the power moves this, never the plan.
    pub bulk_hold: Option<WaitWhy>,
}

/// What a reader gets for one purpose: its own value, made from one snapshot.
#[derive(Clone, Debug)]
pub enum Access<P> {
    /// A pool answers.
    Use {
        pool: P,
        /// The device set the pool runs on: another set is another pool.
        devices: String,
        version: u64,
    },
    /// A resolve runs and no pool serves meanwhile.
    Starting { version: u64 },
    /// It waits, and why.
    Wait {
        why: WaitWhy,
        ends: WaitEnd,
        version: u64,
    },
    /// It cannot run until the user chooses.
    Refused { why: WaitWhy, version: u64 },
    /// There is no engine to run.
    Off { why: OffWhy, version: u64 },
    /// The hub ended.
    Stopped { version: u64 },
}

/// Why a reader has no pool, as a value an answer can carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    Wait(WaitWhy),
    Refused(WaitWhy),
    Off(OffWhy),
    Starting,
    Stopped,
}

impl Reason {
    /// The words of the reason.
    pub fn text(&self) -> String {
        match self {
            Reason::Wait(w) | Reason::Refused(w) => w.text.clone(),
            Reason::Off(o) => o.text().to_owned(),
            Reason::Starting => "the engine is starting".into(),
            Reason::Stopped => "the engine has ended with the hub".into(),
        }
    }
}

impl<P> Access<P> {
    /// The pool that answers, when one does.
    pub fn pool(&self) -> Option<&P> {
        match self {
            Access::Use { pool, .. } => Some(pool),
            _ => None,
        }
    }

    /// Why no pool answers; none when one does.
    pub fn reason(&self) -> Option<Reason> {
        match self {
            Access::Use { .. } => None,
            Access::Starting { .. } => Some(Reason::Starting),
            Access::Wait { why, .. } => Some(Reason::Wait(why.clone())),
            Access::Refused { why, .. } => Some(Reason::Refused(why.clone())),
            Access::Off { why, .. } => Some(Reason::Off(*why)),
            Access::Stopped { .. } => Some(Reason::Stopped),
        }
    }

    /// What a project's sources depend on, typed: the kind and the cause, never the words or the version, so equal
    /// accesses give an equal text and another kind or cause gives another.
    pub fn sig(&self) -> String {
        match self {
            Access::Use { devices, .. } => format!("use:{devices}"),
            Access::Starting { .. } => "starting".into(),
            Access::Wait { why, .. } => format!("wait:{:?}", why.cause),
            Access::Refused { why, .. } => format!("refused:{:?}", why.cause),
            Access::Off { why, .. } => format!("off:{why:?}"),
            Access::Stopped { .. } => "stopped".into(),
        }
    }

    /// The snapshot this access was made from.
    pub fn version(&self) -> u64 {
        match self {
            Access::Use { version, .. }
            | Access::Starting { version }
            | Access::Wait { version, .. }
            | Access::Refused { version, .. }
            | Access::Off { version, .. }
            | Access::Stopped { version } => *version,
        }
    }
}

impl<P: Pool> Snapshot<P> {
    /// The access PURPOSE has on this snapshot: a pure function of the two.
    pub fn access(&self, purpose: Purpose) -> Access<P> {
        let version = self.version;
        if purpose == Purpose::Bulk
            && let Some(why) = &self.bulk_hold
            && matches!(
                self.state,
                EngineState::Ready { .. }
                    | EngineState::Resolving {
                        serving: Some(_),
                        ..
                    }
            )
        {
            return Access::Wait {
                why: why.clone(),
                ends: why.ends(),
                version,
            };
        }
        match &self.state {
            EngineState::Ready { pool, devices }
            | EngineState::Resolving {
                serving: Some((devices, pool)),
                ..
            } => Access::Use {
                pool: pool.clone(),
                devices: devices.clone(),
                version,
            },
            EngineState::Resolving { serving: None, .. } => Access::Starting { version },
            EngineState::Waiting { why, ends } => Access::Wait {
                why: why.clone(),
                ends: *ends,
                version,
            },
            EngineState::Refused { why } => Access::Refused {
                why: why.clone(),
                version,
            },
            EngineState::Off { why } => Access::Off { why: *why, version },
            EngineState::Stopped => Access::Stopped { version },
        }
    }

    /// A resolve is under way and nothing serves meanwhile: a reader that wants an answer waits for the next snapshot.
    pub fn starting(&self) -> bool {
        matches!(self.state, EngineState::Resolving { serving: None, .. })
    }
}

/// What can happen to the engine.
#[derive(Clone, Debug)]
pub enum Event<P> {
    /// The settings, the consent, the install row or the power may have changed: equal inputs are no event.
    Inputs(Inputs),
    /// A GPU or a driver came or went: the machine is read again.
    Devices,
    /// The host's power moved (the host watch's event): true is on battery. Nothing changes when it is the power the
    /// inputs already hold.
    Power(bool),
    /// The machine as read.
    MachineRead(Arc<Machine>),
    /// A resolve ended.
    ResolveDone {
        generation: u64,
        outcome: Outcome<P>,
        extra: Vec<EngineDevice>,
    },
    /// A reader found the engine waiting and asks for another look.
    Ask,
    /// The one-shot recheck of a failed listing is due.
    Recheck { generation: u64 },
    /// The pool's last member ended for good.
    PoolEnded,
    /// The hub ends.
    Stop,
}

/// What the owner does after a transition.
#[derive(Debug)]
pub enum Effect<P> {
    ReadMachine,
    Resolve {
        generation: u64,
        inputs: Inputs,
        machine: Arc<Machine>,
        serving: Option<(String, P)>,
    },
    StopPool(P),
    /// The pool's kept-warm engines start before the first question.
    Warm(P),
    /// On battery: the pool's engines end after their idle time.
    Rest(P),
    ArmDeadline {
        after: Duration,
        generation: u64,
    },
    DisarmDeadline,
}

/// The state and what it is judged by: the one value that [`Core::transition`] changes.
pub struct Core<P: Pool> {
    inputs: Option<Inputs>,
    machine: Option<Arc<Machine>>,
    extra: Vec<EngineDevice>,
    state: EngineState<P>,
    version: u64,
    generation: u64,
    /// Failed listings in a row that no event has changed since.
    failures: u32,
    failed_at: Option<Instant>,
    /// A machine read is under way.
    reading: bool,
    /// A device event came while the machine was being read.
    reread: bool,
    stopped: bool,
}

impl<P: Pool> Core<P> {
    /// The state before the first event: nothing is known, so nothing is asked of the engine yet.
    pub fn new() -> Core<P> {
        Core {
            inputs: None,
            machine: None,
            extra: Vec::new(),
            state: EngineState::Off {
                why: OffWhy::NoConsent,
            },
            version: 0,
            generation: 0,
            failures: 0,
            failed_at: None,
            reading: false,
            reread: false,
            stopped: false,
        }
    }

    pub fn snapshot(&self) -> Snapshot<P> {
        Snapshot {
            version: self.version,
            machine: self.machine.clone(),
            state: self.state.clone(),
            extra: self.extra.clone(),
            bulk_hold: self.bulk_hold(),
        }
    }

    /// Why bulk work waits now, apart from the plan: on battery in `pause` mode (a question still uses the pool).
    fn bulk_hold(&self) -> Option<WaitWhy> {
        let inputs = self.inputs.as_ref()?;
        if !inputs.on_battery {
            return None;
        }
        bulk_hold(&inputs.settings.cfg).map(|text| WaitWhy {
            cause: WaitCause::OnBattery,
            text: text.to_string(),
        })
    }

    /// The failed listings in a row, for the tests.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    fn set(&mut self, state: EngineState<P>) {
        if self.state != state {
            self.state = state;
            self.version += 1;
        }
    }

    /// The power is ON_BATTERY now, where it moves at most the bulk hold and never the plan. The pool that is
    /// ready is told ([`Core::warm`]).
    fn power(&mut self, on_battery: bool) -> Vec<Effect<P>> {
        match self.inputs.as_mut() {
            Some(inputs) if inputs.on_battery != on_battery => inputs.on_battery = on_battery,
            _ => return Vec::new(),
        }
        self.version += 1;
        self.warm()
    }

    /// The pool that is ready is warmed on AC. On battery no engine is started before a request asks for it, and none stays up
    /// past its idle time, in each mode of `search.battery-gpu`.
    fn warm(&self) -> Vec<Effect<P>> {
        let EngineState::Ready { pool, .. } = &self.state else {
            return Vec::new();
        };
        let battery = self.inputs.as_ref().is_some_and(|i| i.on_battery);
        let to = if battery { Effect::Rest } else { Effect::Warm };
        vec![to(pool.clone())]
    }

    fn serving(&self) -> Option<(String, P)> {
        match &self.state {
            EngineState::Ready { pool, devices } => Some((devices.clone(), pool.clone())),
            EngineState::Resolving { serving, .. } => serving.clone(),
            _ => None,
        }
    }

    /// The one writer: EVENT, at NOW, changes the state, and the effects are what the owner then does.
    pub fn transition(&mut self, now: Instant, event: Event<P>) -> Vec<Effect<P>> {
        if self.stopped {
            // a pool that a late resolve made is never left running
            return match event {
                Event::ResolveDone {
                    outcome: Outcome::Ready { pool, .. },
                    ..
                } => vec![Effect::StopPool(pool)],
                _ => Vec::new(),
            };
        }
        match event {
            Event::Inputs(inputs) => {
                if self.inputs.as_ref() == Some(&inputs) {
                    // equal for the plan: the power may still have moved, and that is the snapshot's
                    return self.power(inputs.on_battery);
                }
                self.inputs = Some(inputs);
                self.failures = 0;
                self.evaluate()
            }
            Event::Power(on_battery) => {
                // the readers push the power with the other inputs; this is the event that does not wait for a reader
                let Some(inputs) = self.inputs.as_mut() else {
                    return Vec::new();
                };
                if inputs.on_battery == on_battery {
                    return Vec::new();
                }
                if !power_moves_plan(&inputs.settings.cfg) {
                    return self.power(on_battery);
                }
                inputs.on_battery = on_battery;
                self.failures = 0;
                self.evaluate()
            }
            Event::Devices => {
                self.failures = 0;
                self.machine = None;
                if self.reading {
                    // the read that runs began before this change: it is read once more when it ends
                    self.reread = true;
                    return Vec::new();
                }
                self.read_machine()
            }
            Event::MachineRead(machine) => {
                self.reading = false;
                if self.reread {
                    self.reread = false;
                    return self.read_machine();
                }
                if self
                    .machine
                    .as_deref()
                    .is_none_or(|m| !same_machine(m, &machine))
                {
                    self.version += 1;
                }
                self.machine = Some(machine);
                self.evaluate()
            }
            Event::ResolveDone {
                generation,
                outcome,
                extra,
            } => self.resolved(now, generation, outcome, extra),
            Event::Ask => match &self.state {
                EngineState::Waiting { ends, .. }
                    if ends.recheck
                        && self
                            .failed_at
                            .is_none_or(|at| now.saturating_duration_since(at) >= ASK_GAP) =>
                {
                    self.evaluate()
                }
                _ => Vec::new(),
            },
            Event::Recheck { generation } => match &self.state {
                EngineState::Waiting { ends, .. }
                    if ends.recheck && generation == self.generation =>
                {
                    self.evaluate()
                }
                _ => Vec::new(),
            },
            Event::PoolEnded => match &self.state {
                EngineState::Ready { .. } => {
                    self.failures = 0;
                    self.evaluate()
                }
                _ => Vec::new(),
            },
            Event::Stop => {
                self.stopped = true;
                let pool = self.serving().map(|(_, p)| p);
                self.set(EngineState::Stopped);
                let mut effects = vec![Effect::DisarmDeadline];
                effects.extend(pool.map(Effect::StopPool));
                effects
            }
        }
    }

    fn read_machine(&mut self) -> Vec<Effect<P>> {
        if self.reading {
            return Vec::new();
        }
        self.reading = true;
        vec![Effect::ReadMachine]
    }

    /// The state the inputs and the machine ask for: nothing to run, a machine to read, or a resolve to start.
    fn evaluate(&mut self) -> Vec<Effect<P>> {
        let Some(inputs) = self.inputs.clone() else {
            return Vec::new();
        };
        if !inputs.consented {
            self.set(EngineState::Off {
                why: OffWhy::NoConsent,
            });
            return vec![Effect::DisarmDeadline];
        }
        if inputs.install.is_none() {
            self.set(EngineState::Off {
                why: OffWhy::NotInstalled,
            });
            return vec![Effect::DisarmDeadline];
        }
        let Some(machine) = self.machine.clone() else {
            // a pool that serves keeps serving until the machine is in; with none, a reader waits for the resolve
            let serving = self.serving();
            // a new generation: the result of a resolve that began before this one is old
            self.generation += 1;
            self.set(EngineState::Resolving {
                generation: self.generation,
                serving,
            });
            let mut effects = vec![Effect::DisarmDeadline];
            effects.extend(self.read_machine());
            return effects;
        };
        self.generation += 1;
        let serving = self.serving();
        self.set(EngineState::Resolving {
            generation: self.generation,
            serving: serving.clone(),
        });
        // a question plans as on AC in `pause` mode: the power is the bulk hold's, not the plan's
        let mut inputs = inputs;
        inputs.on_battery = question_on_battery(&inputs.settings.cfg, inputs.on_battery);
        vec![
            Effect::DisarmDeadline,
            Effect::Resolve {
                generation: self.generation,
                inputs,
                machine,
                serving,
            },
        ]
    }

    fn resolved(
        &mut self,
        now: Instant,
        generation: u64,
        outcome: Outcome<P>,
        extra: Vec<EngineDevice>,
    ) -> Vec<Effect<P>> {
        let current = matches!(
            self.state,
            EngineState::Resolving { generation: g, .. } if g == generation
        );
        if !current {
            // a result of an older resolve: a pool it made is not kept, unless it is the one that serves
            return match outcome {
                Outcome::Ready { pool, .. }
                    if !self.serving().is_some_and(|(_, s)| s.same(&pool)) =>
                {
                    vec![Effect::StopPool(pool)]
                }
                _ => Vec::new(),
            };
        }
        self.extra = extra;
        match outcome {
            Outcome::Ready { pool, devices } => {
                self.failures = 0;
                self.set(EngineState::Ready { pool, devices });
                let mut effects = vec![Effect::DisarmDeadline];
                effects.extend(self.warm());
                effects
            }
            Outcome::Off(why) => {
                self.set(EngineState::Off { why });
                vec![Effect::DisarmDeadline]
            }
            Outcome::Refused(why) => {
                self.set(EngineState::Refused { why });
                vec![Effect::DisarmDeadline]
            }
            Outcome::Wait(why) => {
                let ends = why.ends();
                let mut effects = vec![Effect::DisarmDeadline];
                if ends.recheck {
                    self.failures += 1;
                    self.failed_at = Some(now);
                    if let Some(after) = RECHECK.get(self.failures as usize - 1) {
                        effects.push(Effect::ArmDeadline {
                            after: *after,
                            generation: self.generation,
                        });
                    }
                } else {
                    self.failures = 0;
                }
                self.set(EngineState::Waiting { why, ends });
                effects
            }
        }
    }
}

impl<P: Pool> Default for Core<P> {
    fn default() -> Self {
        Core::new()
    }
}

/// Whether two readings of the machine say the same: its GPUs, its driver and its OS.
fn same_machine(a: &Machine, b: &Machine) -> bool {
    format!("{a:?}") == format!("{b:?}")
}

/// What the owner needs from outside: the machine and the resolve.
pub trait Resolver: Send + Sync + 'static {
    type Pool: Pool;

    /// This machine's GPUs and drivers, read now.
    fn read_machine(&self) -> BoxFuture<'static, Machine>;

    /// The plan, and a pool for it (SERVING is the pool that runs with its device set: the same set keeps it).
    fn resolve(
        &self,
        inputs: Inputs,
        machine: Arc<Machine>,
        serving: Option<(String, Self::Pool)>,
    ) -> BoxFuture<'static, (Outcome<Self::Pool>, Vec<EngineDevice>)>;
}

/// The owner: the one writer of the engine's state. Every event is one job of one `Ordered` owner.
pub struct EngineOwner<R: Resolver> {
    core: Mutex<Core<R::Pool>>,
    tx: watch::Sender<Arc<Snapshot<R::Pool>>>,
    jobs: saman::ordered::Ordered,
    resolver: Arc<R>,
    /// The one pending recheck, if any: a dropped task is cancelled.
    deadline: Mutex<Option<crate::clock::Spawned<()>>>,
}

type View<P> = watch::Receiver<Arc<Snapshot<P>>>;

impl<R: Resolver> EngineOwner<R> {
    pub fn new(resolver: R) -> Arc<EngineOwner<R>> {
        let core = Core::new();
        let (tx, _) = watch::channel(Arc::new(core.snapshot()));
        Arc::new(EngineOwner {
            core: Mutex::new(core),
            tx,
            jobs: saman::ordered::Ordered::new("search-engine-owner"),
            resolver: Arc::new(resolver),
            deadline: Mutex::new(None),
        })
    }

    /// The owner starts in TREE, on the runtime the caller runs in.
    pub fn start(&self, tree: &saman::tree::Tree) {
        self.jobs.start(tree);
    }

    /// The resolver the owner runs its effects with.
    pub fn resolver(&self) -> &R {
        &self.resolver
    }

    /// A receiver of the snapshots: the engine's state for a reader that waits on it.
    pub fn view(&self) -> View<R::Pool> {
        self.tx.subscribe()
    }

    /// The snapshot now.
    pub fn snapshot(&self) -> Arc<Snapshot<R::Pool>> {
        self.tx.borrow().clone()
    }

    /// EVENT is handled: its transition, then its effects and what they bring, one at a time. An error means the owner
    /// has ended (the hub's stop).
    pub async fn send(self: &Arc<Self>, event: Event<R::Pool>) {
        let me = self.clone();
        let done = self.jobs.run(async move { me.handle(event).await }).await;
        if let Err(e) = done {
            tracing::debug!("search: the engine's owner has ended: {e}");
        }
    }

    async fn handle(self: &Arc<Self>, first: Event<R::Pool>) {
        let mut events = VecDeque::from([first]);
        while let Some(event) = events.pop_front() {
            let effects = {
                let mut core = saman::lock(&self.core);
                let effects = core.transition(crate::clock::now(), event);
                let snapshot = core.snapshot();
                self.tx.send_if_modified(|s| {
                    let moved = s.version != snapshot.version;
                    if moved {
                        *s = Arc::new(snapshot);
                    }
                    moved
                });
                effects
            };
            for effect in effects {
                match effect {
                    Effect::ReadMachine => {
                        let machine = self.resolver.read_machine().await;
                        events.push_back(Event::MachineRead(Arc::new(machine)));
                    }
                    Effect::Resolve {
                        generation,
                        inputs,
                        machine,
                        serving,
                    } => {
                        let (outcome, extra) =
                            self.resolver.resolve(inputs, machine, serving).await;
                        events.push_back(Event::ResolveDone {
                            generation,
                            outcome,
                            extra,
                        });
                    }
                    Effect::StopPool(pool) => pool.stop().await,
                    Effect::Warm(pool) => pool.warm(),
                    Effect::Rest(pool) => pool.rest(),
                    Effect::ArmDeadline { after, generation } => self.arm(after, generation),
                    Effect::DisarmDeadline => self.disarm(),
                }
            }
        }
    }

    /// The one-shot recheck: after AFTER one event, never a repeating tick.
    fn arm(self: &Arc<Self>, after: Duration, generation: u64) {
        self.disarm();
        let me = self.clone();
        // no event can say that a driver that failed a listing is free now: this is the one allowed deadline
        let task = crate::clock::spawn("search:engine-recheck", async move {
            crate::clock::sleep(after).await;
            me.send(Event::Recheck { generation }).await;
        });
        *saman::lock(&self.deadline) = Some(task);
    }

    /// The pending recheck, if any, ends (a dropped handle would let the task run on).
    fn disarm(&self) {
        if let Some(task) = saman::lock(&self.deadline).take() {
            task.abort();
        }
    }

    /// The hub's inputs for the engine now; equal inputs change nothing.
    pub async fn set_inputs(self: &Arc<Self>, inputs: Inputs) {
        self.send(Event::Inputs(inputs)).await;
    }

    /// PURPOSE's access to the engine, from the snapshot at its start. A resolve that nothing serves meanwhile is
    /// waited for (its end is an event); a wait that may be looked at again is asked about once.
    pub async fn access(self: &Arc<Self>, purpose: Purpose) -> Access<R::Pool> {
        let mut view = self.view();
        let first = view.borrow_and_update().clone();
        if let EngineState::Waiting { ends, .. } = &first.state
            && ends.recheck
        {
            self.send(Event::Ask).await;
        }
        loop {
            let now = view.borrow_and_update().clone();
            if !now.starting() {
                return now.access(purpose);
            }
            if view.changed().await.is_err() {
                return now.access(purpose);
            }
        }
    }

    /// The machine's GPUs and drivers are read again.
    pub async fn devices_changed(self: &Arc<Self>) {
        self.send(Event::Devices).await;
    }

    /// The host's power moved: ON_BATTERY is whether it is on battery now.
    pub async fn power_changed(self: &Arc<Self>, on_battery: bool) {
        self.send(Event::Power(on_battery)).await;
    }

    /// The pool ended for good.
    pub async fn pool_ended(self: &Arc<Self>) {
        self.send(Event::PoolEnded).await;
    }

    /// The hub ends: the pool stops, and nothing changes the state after it.
    pub async fn stop(self: &Arc<Self>) {
        self.send(Event::Stop).await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::engine_pick::BatteryGpu;
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A stand-in pool: an id, and a count of the stops it got.
    #[derive(Clone, Debug)]
    struct Fake(u64, Arc<AtomicU64>);

    impl Pool for Fake {
        fn same(&self, other: &Self) -> bool {
            self.0 == other.0
        }

        fn warm(&self) {}

        fn rest(&self) {}

        fn stop(self) -> BoxFuture<'static, ()> {
            Box::pin(async move {
                self.1.fetch_add(1, Ordering::SeqCst);
            })
        }
    }

    /// Inputs where the power moves the plan (`igpu`: on battery only the integrated GPU runs, and this world has none);
    /// the `pause` mode, where the power moves no plan, has its own test.
    fn inputs(consented: bool, installed: bool, battery: bool) -> Inputs {
        let mut settings = EngineSettings::default();
        settings.cfg.battery = BatteryGpu::Integrated;
        Inputs {
            consented,
            settings,
            on_battery: battery,
            install: installed.then(|| InstallView {
                version: "v1".into(),
                assets: vec!["a".into()],
            }),
        }
    }

    fn why(cause: WaitCause) -> WaitWhy {
        WaitWhy {
            cause,
            text: format!("{cause:?}"),
        }
    }

    /// The world a property run lives in: what the machine and the settings say now.
    #[derive(Clone, Debug)]
    struct World {
        consented: bool,
        installed: bool,
        battery: bool,
        /// The device listing fails (a passing fault).
        listing_fault: bool,
        /// The driver does not answer.
        driver_down: bool,
        /// No usable GPU, no choice made.
        no_gpu: bool,
        /// A change of the devices changed this: the machine's reading.
        gpus: u32,
    }

    impl World {
        fn inputs(&self) -> Inputs {
            inputs(self.consented, self.installed, self.battery)
        }

        /// What a resolve says in this world.
        fn outcome(&self, pools: &mut u64) -> Outcome<Fake> {
            if self.no_gpu {
                return Outcome::Refused(why(WaitCause::NoGpuChoice));
            }
            if self.driver_down {
                return Outcome::Wait(why(WaitCause::Vendor));
            }
            if self.listing_fault {
                return Outcome::Wait(why(WaitCause::Listing));
            }
            if self.battery {
                return Outcome::Wait(why(WaitCause::OnBattery));
            }
            *pools += 1;
            Outcome::Ready {
                pool: Fake(*pools, Arc::new(AtomicU64::new(0))),
                devices: format!("gpus={}", self.gpus),
            }
        }
    }

    /// A simulation of the owner: effects run at once, results arrive in any order, a restart drops everything.
    struct Sim {
        core: Core<Fake>,
        world: World,
        now: Instant,
        pools: u64,
        /// Effects that were asked and not run: results that are on their way.
        pending: Vec<Event<Fake>>,
        deadline: Option<(Instant, u64)>,
        stops: Vec<Fake>,
    }

    fn machine(gpus: u32) -> Arc<Machine> {
        Arc::new(Machine {
            os: "linux".into(),
            arch: "x86_64".into(),
            nvidia_driver: Some(gpus),
            ..Machine::default()
        })
    }

    impl Sim {
        fn new(world: World) -> Sim {
            Sim {
                core: Core::new(),
                world,
                now: crate::clock::now(),
                pools: 0,
                pending: Vec::new(),
                deadline: None,
                stops: Vec::new(),
            }
        }

        fn send(&mut self, event: Event<Fake>) {
            let effects = self.core.transition(self.now, event);
            for e in effects {
                match e {
                    Effect::ReadMachine => self
                        .pending
                        .push(Event::MachineRead(machine(self.world.gpus))),
                    Effect::Resolve { generation, .. } => {
                        let outcome = self.world.outcome(&mut self.pools);
                        self.pending.push(Event::ResolveDone {
                            generation,
                            outcome,
                            extra: Vec::new(),
                        });
                    }
                    Effect::StopPool(p) => self.stops.push(p),
                    Effect::Warm(p) | Effect::Rest(p) => {
                        let served = self.core.serving();
                        assert!(
                            served.is_some_and(|(_, s)| s.same(&p)),
                            "only the pool that serves is told"
                        );
                    }
                    Effect::ArmDeadline { after, generation } => {
                        assert!(self.deadline.is_none(), "two deadlines pending");
                        self.deadline = Some((self.now + after, generation));
                    }
                    Effect::DisarmDeadline => self.deadline = None,
                }
            }
        }

        /// The state's own check (properties 1, 2 and 8).
        fn check(&self) {
            let snap = self.core.snapshot();
            if let EngineState::Waiting { why, ends } = &snap.state {
                assert_eq!(*ends, why.ends(), "a wait names the ends of its cause");
                assert!(
                    ends.events.has(EventSet::SETTINGS),
                    "a settings change ends every wait"
                );
            }
            if !matches!(snap.state, EngineState::Waiting { .. }) {
                assert!(
                    self.deadline.is_none(),
                    "a deadline is armed with no wait that rechecks: {:?}",
                    snap.state
                );
            }
        }
    }

    /// A small deterministic generator: one seed, one run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn fresh_world(r: &mut Rng) -> World {
        World {
            consented: r.below(4) != 0,
            installed: r.below(4) != 0,
            battery: r.below(3) == 0,
            listing_fault: r.below(3) == 0,
            driver_down: r.below(5) == 0,
            no_gpu: r.below(6) == 0,
            gpus: 1,
        }
    }

    /// The state a world gives when every event has been delivered and every result is in.
    fn settle(sim: &mut Sim) {
        for _ in 0..50 {
            let events = std::mem::take(&mut sim.pending);
            if events.is_empty() {
                break;
            }
            for e in events {
                sim.send(e);
            }
        }
        sim.check();
    }

    #[test]
    fn a_wait_ends_by_the_events_it_names_and_never_outlives_its_cause() {
        for seed in 1..400u64 {
            let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut sim = Sim::new(fresh_world(&mut r));
            for _ in 0..60 {
                match r.below(9) {
                    0 => {
                        sim.world.listing_fault = r.below(2) == 0;
                        sim.send(Event::Inputs(sim.world.inputs()));
                    }
                    1 => {
                        sim.world.battery = r.below(2) == 0;
                        sim.send(Event::Inputs(sim.world.inputs()));
                    }
                    2 => {
                        sim.world.consented = r.below(4) != 0;
                        sim.world.installed = r.below(4) != 0;
                        sim.send(Event::Inputs(sim.world.inputs()));
                    }
                    3 => {
                        sim.world.driver_down = r.below(2) == 0;
                        sim.world.no_gpu = r.below(5) == 0;
                        sim.world.gpus = r.below(3) as u32;
                        sim.send(Event::Devices);
                    }
                    4 => sim.send(Event::Ask),
                    5 => {
                        // a result arrives, in any order
                        if !sim.pending.is_empty() {
                            let i = r.below(sim.pending.len() as u64) as usize;
                            let e = sim.pending.remove(i);
                            sim.send(e);
                        }
                    }
                    6 => {
                        sim.now += Duration::from_secs(r.below(400));
                        if let Some((at, generation)) = sim.deadline
                            && at <= sim.now
                        {
                            sim.deadline = None;
                            sim.send(Event::Recheck { generation });
                        }
                    }
                    7 => sim.send(Event::PoolEnded),
                    _ => {
                        // a stale result: an old generation with a pool
                        sim.pools += 1;
                        let pool = Fake(sim.pools, Arc::new(AtomicU64::new(0)));
                        sim.send(Event::ResolveDone {
                            generation: 0,
                            outcome: Outcome::Ready {
                                pool,
                                devices: "stale".into(),
                            },
                            extra: Vec::new(),
                        });
                    }
                }
                sim.check();
            }
            // property 2: with the cause cleared and the events delivered, the wait is over
            settle(&mut sim);
            sim.world.listing_fault = false;
            sim.world.driver_down = false;
            sim.world.no_gpu = false;
            sim.world.battery = false;
            sim.world.consented = true;
            sim.world.installed = true;
            sim.now += Duration::from_secs(600);
            sim.send(Event::Devices);
            sim.send(Event::Inputs(sim.world.inputs()));
            settle(&mut sim);
            assert!(
                matches!(sim.core.snapshot().state, EngineState::Ready { .. }),
                "seed {seed}: the cause is gone and the events came, yet {:?}",
                sim.core.snapshot().state
            );
            // property 6: a stale result never changes the state
            let before = sim.core.snapshot().version;
            sim.pools += 1;
            let pool = Fake(sim.pools, Arc::new(AtomicU64::new(0)));
            sim.send(Event::ResolveDone {
                generation: 0,
                outcome: Outcome::Wait(why(WaitCause::Listing)),
                extra: Vec::new(),
            });
            sim.send(Event::ResolveDone {
                generation: 0,
                outcome: Outcome::Ready {
                    pool,
                    devices: "x".into(),
                },
                extra: Vec::new(),
            });
            assert_eq!(sim.core.snapshot().version, before, "seed {seed}");
        }
    }

    #[test]
    fn stop_works_from_every_state_and_nothing_changes_after_it() {
        for seed in 1..300u64 {
            let mut r = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
            let mut sim = Sim::new(fresh_world(&mut r));
            sim.send(Event::Inputs(sim.world.inputs()));
            for _ in 0..r.below(8) {
                if !sim.pending.is_empty() {
                    let e = sim.pending.remove(0);
                    sim.send(e);
                }
            }
            // half of the runs stop while a new resolve runs on a pool that serves
            if r.below(2) == 0 {
                settle(&mut sim);
                sim.world.gpus += 1;
                sim.send(Event::Devices);
                sim.send(Event::Inputs(sim.world.inputs()));
                for e in std::mem::take(&mut sim.pending) {
                    if matches!(e, Event::MachineRead(_)) {
                        sim.send(e);
                    } else {
                        sim.pending.push(e);
                    }
                }
            }
            let serving = sim
                .core
                .snapshot()
                .access(Purpose::Question)
                .pool()
                .cloned();
            sim.send(Event::Stop);
            if let Some(pool) = serving {
                assert!(
                    sim.stops.iter().any(|s| s.same(&pool)),
                    "seed {seed}: the pool that served was left running by the stop"
                );
            }
            assert!(
                matches!(sim.core.snapshot().state, EngineState::Stopped),
                "seed {seed}"
            );
            assert!(sim.deadline.is_none());
            let v = sim.core.snapshot().version;
            // everything that was on its way, and everything new, changes nothing; a pool that arrives is stopped
            let late = std::mem::take(&mut sim.pending);
            let stops_before = sim.stops.len();
            let mut arrived = 0;
            for e in late {
                if matches!(
                    e,
                    Event::ResolveDone {
                        outcome: Outcome::Ready { .. },
                        ..
                    }
                ) {
                    arrived += 1;
                }
                sim.send(e);
            }
            sim.send(Event::Inputs(inputs(true, true, false)));
            sim.send(Event::Devices);
            sim.send(Event::Ask);
            assert_eq!(sim.core.snapshot().version, v, "seed {seed}");
            assert_eq!(sim.stops.len(), stops_before + arrived, "seed {seed}");
        }
    }

    #[test]
    fn a_restart_gives_the_state_of_a_fresh_start_in_the_same_world() {
        for seed in 1..300u64 {
            let mut r = Rng(seed.wrapping_mul(0x1234_5678_9ABC_DEF1));
            let world = fresh_world(&mut r);
            // a start: the owner is made from the inputs, whatever an older one held
            let start = || {
                let mut sim = Sim::new(world.clone());
                sim.send(Event::Inputs(sim.world.inputs()));
                settle(&mut sim);
                sim
            };
            let run = |restarts: u32| {
                let mut sim = start();
                for _ in 0..restarts {
                    sim = start();
                }
                let state = sim.core.snapshot().state;
                match state {
                    EngineState::Off { why } => format!("off {why:?}"),
                    EngineState::Waiting { why, .. } => format!("wait {:?}", why.cause),
                    EngineState::Refused { why } => format!("refused {:?}", why.cause),
                    EngineState::Ready { devices, .. } => format!("ready {devices}"),
                    other => format!("{other:?}"),
                }
            };
            assert_eq!(run(0), run(1), "seed {seed}: a restart changed the state");
            assert_eq!(
                run(1),
                run(2),
                "seed {seed}: two restarts changed the state"
            );
        }
    }

    #[test]
    fn a_failed_listing_arms_two_deadlines_and_then_none() {
        let mut sim = Sim::new(World {
            consented: true,
            installed: true,
            battery: false,
            listing_fault: true,
            driver_down: false,
            no_gpu: false,
            gpus: 1,
        });
        sim.send(Event::Inputs(sim.world.inputs()));
        settle(&mut sim);
        assert!(matches!(
            sim.core.snapshot().state,
            EngineState::Waiting { .. }
        ));
        let mut armed = 0;
        for _ in 0..5 {
            let Some((at, generation)) = sim.deadline.take() else {
                break;
            };
            armed += 1;
            sim.now = at;
            sim.send(Event::Recheck { generation });
            settle(&mut sim);
        }
        assert_eq!(armed, 2, "30 s, then 5 min, then none");
        assert!(sim.deadline.is_none());
        // an ask older than the gap looks again; a second one at once does not
        sim.now += ASK_GAP;
        let before = sim.core.failures();
        sim.send(Event::Ask);
        assert!(!sim.pending.is_empty(), "the ask started a resolve");
        settle(&mut sim);
        assert_eq!(sim.core.failures(), before + 1);
        sim.send(Event::Ask);
        assert!(sim.pending.is_empty(), "an ask inside the gap is no event");
    }

    #[test]
    fn a_pool_keeps_serving_while_a_new_resolve_runs() {
        let mut sim = Sim::new(World {
            consented: true,
            installed: true,
            battery: false,
            listing_fault: false,
            driver_down: false,
            no_gpu: false,
            gpus: 1,
        });
        sim.send(Event::Inputs(sim.world.inputs()));
        settle(&mut sim);
        assert!(matches!(
            sim.core.snapshot().state,
            EngineState::Ready { .. }
        ));
        sim.world.gpus = 2;
        sim.send(Event::Devices);
        // the machine is being read again: the pool still answers
        let access = sim.core.snapshot().access(Purpose::Question);
        assert!(access.pool().is_some(), "{access:?}");
        settle(&mut sim);
        assert!(matches!(
            sim.core.snapshot().state,
            EngineState::Ready { .. }
        ));
    }

    /// B2-c. What a project's sources depend on is typed: one text for one kind and cause whatever the words or the
    /// snapshot's version, another text for another kind or cause. The hub re-derives the sources when it changes.
    #[test]
    fn the_sources_signature_is_typed_and_not_the_words_nor_the_version() {
        let snap = |version: u64, state: EngineState<Fake>| Snapshot {
            version,
            machine: None,
            state,
            extra: Vec::new(),
            bulk_hold: None,
        };
        let wait = |cause: WaitCause, text: &str| {
            let why = WaitWhy {
                cause,
                text: text.into(),
            };
            EngineState::Waiting {
                ends: why.ends(),
                why,
            }
        };
        let sig = |s: Snapshot<Fake>| s.access(Purpose::Bulk).sig();
        let listing = sig(snap(1, wait(WaitCause::Listing, "one")));
        assert_eq!(
            listing,
            sig(snap(9, wait(WaitCause::Listing, "other words"))),
            "the same kind and cause: the same text"
        );
        let all = [
            listing,
            sig(snap(1, wait(WaitCause::OnBattery, "one"))),
            sig(snap(
                1,
                EngineState::Off {
                    why: OffWhy::NotInstalled,
                },
            )),
            sig(snap(
                1,
                EngineState::Off {
                    why: OffWhy::NoConsent,
                },
            )),
            sig(snap(1, EngineState::Stopped)),
            sig(snap(
                1,
                EngineState::Ready {
                    pool: Fake(1, Arc::new(AtomicU64::new(0))),
                    devices: "d".into(),
                },
            )),
        ];
        for (i, a) in all.iter().enumerate() {
            assert!(!a.is_empty(), "{i}");
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    /// B2-d (decision 6). In `pause` mode the power moves no plan: a question keeps the engine on battery and bulk work
    /// waits for AC, both from one snapshot, with no new resolve; the charger moves only the snapshot.
    #[test]
    fn in_pause_mode_a_question_keeps_the_engine_on_battery_and_bulk_work_waits_for_ac() {
        let now = crate::clock::now();
        let pause = |battery: bool| {
            let mut i = inputs(true, true, battery);
            i.settings.cfg.battery = BatteryGpu::Pause;
            i
        };
        let mut core: Core<Fake> = Core::new();
        core.transition(now, Event::Inputs(pause(false)));
        let effects = core.transition(now, Event::MachineRead(machine(1)));
        let generation = effects
            .iter()
            .find_map(|e| match e {
                Effect::Resolve { generation, .. } => Some(*generation),
                _ => None,
            })
            .expect("the machine is in: a resolve starts");
        core.transition(
            now,
            Event::ResolveDone {
                generation,
                outcome: Outcome::Ready {
                    pool: Fake(1, Arc::new(AtomicU64::new(0))),
                    devices: "d".into(),
                },
                extra: Vec::new(),
            },
        );
        let on_ac = core.snapshot();
        assert!(on_ac.access(Purpose::Question).pool().is_some());
        assert!(on_ac.access(Purpose::Bulk).pool().is_some());
        // the charger is pulled, as a reader's inputs say it
        let effects = core.transition(now, Event::Inputs(pause(true)));
        assert!(
            matches!(effects.as_slice(), [Effect::Rest(_)]),
            "a power move alone resolves nothing: {effects:?}"
        );
        let on_battery = core.snapshot();
        assert!(on_battery.version > on_ac.version, "the snapshot moved");
        assert!(on_battery.access(Purpose::Question).pool().is_some());
        match on_battery.access(Purpose::Bulk) {
            Access::Wait { why, .. } => assert_eq!(why.cause, WaitCause::OnBattery),
            other => panic!("bulk work does not wait on battery: {:?}", other.reason()),
        }
        // the same fact by the host watch's event
        let effects = core.transition(now, Event::Power(false));
        assert!(
            matches!(effects.as_slice(), [Effect::Warm(_)]),
            "the charger only warms the pool: {effects:?}"
        );
        assert!(core.snapshot().access(Purpose::Bulk).pool().is_some());
        let effects = core.transition(now, Event::Power(true));
        assert!(
            matches!(effects.as_slice(), [Effect::Rest(_)]),
            "{effects:?}"
        );
        assert!(core.snapshot().access(Purpose::Bulk).pool().is_none());
        assert!(core.snapshot().access(Purpose::Question).pool().is_some());
    }

    /// The pool is warmed when it is ready on AC. On battery it is not, in any mode where it is ready: its engines rest, and the
    /// charger warms them.
    #[test]
    fn a_ready_pool_is_warmed_on_ac_and_rests_on_battery_until_the_charger_comes() {
        let now = crate::clock::now();
        for mode in [BatteryGpu::Pause, BatteryGpu::Discrete] {
            for battery in [false, true] {
                let mut i = inputs(true, true, battery);
                i.settings.cfg.battery = mode;
                let mut core: Core<Fake> = Core::new();
                core.transition(now, Event::Inputs(i));
                core.transition(now, Event::MachineRead(machine(1)));
                let effects = core.transition(
                    now,
                    Event::ResolveDone {
                        generation: core.generation,
                        outcome: Outcome::Ready {
                            pool: Fake(1, Arc::new(AtomicU64::new(0))),
                            devices: "d".into(),
                        },
                        extra: Vec::new(),
                    },
                );
                let warmed = |e: &[Effect<Fake>]| e.iter().any(|e| matches!(e, Effect::Warm(_)));
                let rests = |e: &[Effect<Fake>]| e.iter().any(|e| matches!(e, Effect::Rest(_)));
                assert_eq!(
                    (warmed(&effects), rests(&effects)),
                    (!battery, battery),
                    "{mode:?}, on battery: {battery}"
                );
                for on_battery in [!battery, battery] {
                    let effects = core.transition(now, Event::Power(on_battery));
                    assert_eq!(
                        (warmed(&effects), rests(&effects)),
                        (!on_battery, on_battery),
                        "{mode:?}, the power goes to battery: {on_battery}"
                    );
                }
            }
        }
    }

    /// In `dgpu` mode the plan on battery is the plan on AC: a power move resolves nothing, and bulk work keeps the engine.
    #[test]
    fn in_dgpu_mode_a_power_move_resolves_nothing() {
        let now = crate::clock::now();
        let dgpu = |battery: bool| {
            let mut i = inputs(true, true, battery);
            i.settings.cfg.battery = BatteryGpu::Discrete;
            i
        };
        let mut core: Core<Fake> = Core::new();
        core.transition(now, Event::Inputs(dgpu(false)));
        let effects = core.transition(now, Event::MachineRead(machine(1)));
        let generation = effects
            .iter()
            .find_map(|e| match e {
                Effect::Resolve { generation, .. } => Some(*generation),
                _ => None,
            })
            .expect("the machine is in: a resolve starts");
        core.transition(
            now,
            Event::ResolveDone {
                generation,
                outcome: Outcome::Ready {
                    pool: Fake(1, Arc::new(AtomicU64::new(0))),
                    devices: "d".into(),
                },
                extra: Vec::new(),
            },
        );
        for event in [
            Event::Power(true),
            Event::Power(false),
            Event::Inputs(dgpu(true)),
        ] {
            let effects = core.transition(now, event);
            assert!(
                matches!(effects.as_slice(), [Effect::Warm(_) | Effect::Rest(_)]),
                "{effects:?}"
            );
            assert!(core.snapshot().access(Purpose::Bulk).pool().is_some());
            assert!(core.snapshot().access(Purpose::Question).pool().is_some());
        }
    }

    /// B2-b. The host watch's power event re-resolves when the power moved, and never when it is the power the inputs
    /// hold; before any inputs it does nothing (no reader has asked for the engine).
    #[test]
    fn a_power_event_re_resolves_only_when_the_power_moved() {
        let mut sim = Sim::new(World {
            consented: true,
            installed: true,
            battery: false,
            listing_fault: false,
            driver_down: false,
            no_gpu: false,
            gpus: 1,
        });
        let mut fresh: Core<Fake> = Core::new();
        assert!(fresh.transition(sim.now, Event::Power(true)).is_empty());
        sim.send(Event::Inputs(sim.world.inputs()));
        settle(&mut sim);
        assert!(matches!(
            sim.core.snapshot().state,
            EngineState::Ready { .. }
        ));
        let version = sim.core.snapshot().version;
        sim.send(Event::Power(false));
        assert!(
            sim.pending.is_empty(),
            "the power did not move: nothing to resolve"
        );
        assert_eq!(sim.core.snapshot().version, version);
        // the charger is pulled: the plan is made again, and on battery it waits
        sim.world.battery = true;
        sim.send(Event::Power(true));
        assert!(!sim.pending.is_empty(), "the power moved: a resolve is due");
        settle(&mut sim);
        match sim.core.snapshot().state {
            EngineState::Waiting { why, .. } => assert_eq!(why.cause, WaitCause::OnBattery),
            other => panic!("{other:?}"),
        }
        // plugged in again: the wait ends with the event, no reader asked
        sim.world.battery = false;
        sim.send(Event::Power(false));
        settle(&mut sim);
        assert!(matches!(
            sim.core.snapshot().state,
            EngineState::Ready { .. }
        ));
    }

    /// A resolver that answers from a script: the next outcome for each resolve.
    struct Script {
        outcomes: Mutex<VecDeque<Outcome<Fake>>>,
    }

    impl Resolver for Script {
        type Pool = Fake;

        fn read_machine(&self) -> BoxFuture<'static, Machine> {
            Box::pin(async { Machine::default() })
        }

        fn resolve(
            &self,
            _inputs: Inputs,
            _machine: Arc<Machine>,
            _serving: Option<(String, Fake)>,
        ) -> BoxFuture<'static, (Outcome<Fake>, Vec<EngineDevice>)> {
            let next = saman::lock(&self.outcomes)
                .pop_front()
                .expect("a scripted outcome for each resolve");
            Box::pin(async move { (next, Vec::new()) })
        }
    }

    /// Two queries at the same time with different engine reasons: A holds a wait that names a failed listing, the
    /// state then moves to ready and B gets the pool. A's answer still names its own reason and its own snapshot
    /// version; B's names none. Neither reads a field that the other one moved.
    #[test]
    fn two_queries_at_the_same_time_each_keep_their_own_reason() {
        saman::block_on_current(async {
            let clock = stund::Manual::default();
            let _on = clock.on_this_thread();
            let owner = EngineOwner::new(Script {
                outcomes: Mutex::new(VecDeque::from([
                    Outcome::Wait(why(WaitCause::Listing)),
                    Outcome::Ready {
                        pool: Fake(1, Arc::new(AtomicU64::new(0))),
                        devices: "d".into(),
                    },
                ])),
            });
            let tree = saman::tree::Tree::new("test-owner", saman::tree::Mode::InOrder);
            owner.start(&tree);
            owner.set_inputs(inputs(true, true, false)).await;
            let a = owner.access(Purpose::Question).await;
            assert!(matches!(a, Access::Wait { .. }), "{a:?}");
            // the listing answers on the next look: an ask after the gap
            clock.advance(ASK_GAP);
            let b = owner.access(Purpose::Question).await;
            assert!(b.pool().is_some(), "{b:?}");
            // A's answer is a value of its own snapshot
            let reason = a.reason().expect("A has a reason");
            assert_eq!(reason.text(), format!("{:?}", WaitCause::Listing));
            assert!(b.reason().is_none());
            assert!(a.version() < b.version(), "{} {}", a.version(), b.version());
            owner.stop().await;
        })
    }
}
