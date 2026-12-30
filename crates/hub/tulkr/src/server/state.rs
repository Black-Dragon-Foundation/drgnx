//! The states of one server, as a pure step (docs/develop/standards/control-loops.md): no clock, no process, no file.
//! The actor of a key is the one owner of its [`State`]; it gives each event here and does the actions that come back.
//! Time comes in as the milliseconds of [`Facts`]. This module names no server.

use std::collections::BTreeSet;

/// Why a server is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Off {
    /// Nobody asked yet.
    #[default]
    NotAsked,
    /// Nobody asked for the idle time.
    Idle,
    /// The user stopped it: no question starts it again.
    User,
}

/// Why a server may not run now. Each leaves by the event that changes the fact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The user has not allowed servers on this machine (`servers.here`).
    NotAllowedHere,
    /// The user turned this server off (`servers.ID.on`).
    TurnedOff,
    /// No pack names a server for the language.
    NoServer,
    /// The program is not there.
    NotInstalled { pack: String, server: String },
    /// The folder is not one that the user trusts.
    NotTrusted,
    /// The server cannot work without the project's code, and the user has not allowed that.
    NeedsProjectCode,
    /// It does not fit: what it needs and what is free, in MiB.
    NoRoom { need: u64, free: u64 },
    /// The deny list cannot be read.
    DenyListBroken { why: String },
    /// The full sandbox is not there.
    NoSandbox { why: String },
    /// The start failed, or the server said that it cannot work.
    Failed { why: String },
}

impl Refusal {
    pub fn words(&self) -> String {
        match self {
            Refusal::NotAllowedHere => {
                "language servers are off on this machine: `drgnx servers allow`".into()
            }
            Refusal::TurnedOff => "the user turned this server off".into(),
            Refusal::NoServer => "no pack names a language server for this file".into(),
            Refusal::NotInstalled { pack, server } => format!(
                "the server {server} of the pack {pack} is not installed: give the full path of its program as its command in `servers.each`"
            ),
            Refusal::NotTrusted => "the folder is not trusted: `drgnx trust add PATH`".into(),
            Refusal::NeedsProjectCode => {
                "the server cannot work without running the project's code, which the user has not allowed (servers.project-code)".into()
            }
            Refusal::NoRoom { need, free } => {
                format!("it needs {need} MiB and {free} MiB are free")
            }
            Refusal::DenyListBroken { why } => format!("the deny list cannot be read: {why}"),
            Refusal::NoSandbox { why } => format!("the sandbox is not available: {why}"),
            Refusal::Failed { why } => why.clone(),
        }
    }
}

/// Why a server was asked to end, and so what follows its exit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    Idle,
    User,
    Refused(Refusal),
    /// It went above its memory mark: it starts again, one time.
    Mark,
    /// It went above its memory mark again.
    TooLarge {
        peak: u64,
        limit: u64,
    },
    /// It starts again: new settings or a new version.
    Restart,
}

/// Where a server is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Unasked,
    Off(Off),
    Refused(Refusal),
    Starting,
    Loading(String),
    /// It answers, and holds the text of this view.
    Ready {
        view: u64,
    },
    /// It answers the questions of one view.
    Turn {
        view: u64,
    },
    TooLarge {
        peak: u64,
        limit: u64,
    },
    /// It ended without a stop too often: only the user starts it.
    Crashed {
        count: u32,
        log: String,
    },
    Stopping(Stop),
}

impl Phase {
    /// Whether the server's process exists in this phase.
    pub fn runs(&self) -> bool {
        matches!(
            self,
            Phase::Starting
                | Phase::Loading(_)
                | Phase::Ready { .. }
                | Phase::Turn { .. }
                | Phase::Stopping(_)
        )
    }

    /// The word of the phase, for the status.
    pub fn name(&self) -> &'static str {
        match self {
            Phase::Unasked | Phase::Off(_) => "off",
            Phase::Refused(_) => "refused",
            Phase::Starting => "starting",
            Phase::Loading(_) => "loading",
            Phase::Ready { .. } => "ready",
            Phase::Turn { .. } => "busy",
            Phase::TooLarge { .. } => "too large",
            Phase::Crashed { .. } => "crashed",
            Phase::Stopping(_) => "stopping",
        }
    }
}

/// What the actor of a key keeps. [`Server::step`] is its one writer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    phase: Phase,
    /// When the server ended without a stop, within the window.
    crashes: Vec<u64>,
    /// When it last went above its memory mark.
    mark: Option<u64>,
    /// What holds it: (who, what), as an editor's window and its open file.
    holds: BTreeSet<(String, String)>,
    /// The number of the idle timer that counts: an older one does nothing.
    idle: u64,
    /// A question or the user asked for it while it could not run.
    wanted: bool,
}

impl State {
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn holds(&self) -> usize {
        self.holds.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A question came. The refusal is what the facts say now.
    Question(Option<Refusal>),
    /// A fact changed: a setting, the trust, the deny list, a pack.
    Facts(Option<Refusal>),
    /// The memory limit or the server's settings changed.
    Limit,
    /// The server says that it still loads.
    Loading(String),
    /// The server says that it is ready.
    Ready,
    /// The server says that it cannot work.
    Failed(String),
    /// The process is gone. With the peak and the limit, in MiB, when the kernel ended it for memory.
    Exited {
        log: String,
        killed_for_memory: Option<(u64, u64)>,
    },
    /// No process came to be.
    StartFailed(Refusal),
    TurnBegan(u64),
    TurnEnded,
    /// The process went above its memory mark: its peak and its limit, in MiB.
    HighMark {
        peak: u64,
        limit: u64,
    },
    Hold(String, String),
    Release(String, String),
    /// Everything that WHO holds goes.
    Closed(String),
    IdleFired(u64),
    StopDeadline,
    UserStart(Option<Refusal>),
    UserStop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    /// Ask the server to end.
    Stop,
    Kill,
    ArmIdle {
        number: u64,
        after_ms: u64,
    },
    ArmStopDeadline {
        after_ms: u64,
    },
}

/// Why an action is done, for the log and the status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    Asked,
    Refused(Refusal),
    Crash { count: u32 },
    AboveMark { peak: u64 },
    TooLarge { peak: u64, limit: u64 },
    Idle { after_ms: u64 },
    User,
    Deadline,
    Changed,
}

impl styri::Reason for Reason {
    fn code(&self) -> &'static str {
        match self {
            Reason::Asked => "asked",
            Reason::Refused(_) => "refused",
            Reason::Crash { .. } => "crash",
            Reason::AboveMark { .. } => "above-mark",
            Reason::TooLarge { .. } => "too-large",
            Reason::Idle { .. } => "idle",
            Reason::User => "user",
            Reason::Deadline => "deadline",
            Reason::Changed => "changed",
        }
    }

    fn words(&self) -> String {
        match self {
            Reason::Asked => "a question came".into(),
            Reason::Refused(r) => r.words(),
            Reason::Crash { count } => format!("it ended by itself ({count} times)"),
            Reason::AboveMark { peak } => format!("it went above its memory mark with {peak} MiB"),
            Reason::TooLarge { peak, limit } => {
                format!("it reached {peak} MiB and its limit is {limit} MiB")
            }
            Reason::Idle { after_ms } => format!("nobody asked for {} s", after_ms / 1000),
            Reason::User => "the user asked".into(),
            Reason::Deadline => "it did not end in time".into(),
            Reason::Changed => "what it runs with changed".into(),
        }
    }
}

/// The one signal of a step: the time.
#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    pub now_ms: u64,
}

/// One snapshot of the `servers.*` settings.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub idle_ms: u64,
    /// How often a server that ended by itself starts again within the window.
    pub restarts: u32,
    pub window_ms: u64,
    pub stop_deadline_ms: u64,
}

type Decision = styri::Decision<Action, Reason>;

/// The loop of one server.
pub struct Server;

impl styri::Loop for Server {
    type State = State;
    type Facts = Facts;
    type Event = Event;
    type Action = Action;
    type Reason = Reason;
    type Targets = ();
    type Settings = Settings;

    fn step(
        state: &State,
        facts: &Facts,
        event: &Event,
        _targets: &(),
        settings: &Settings,
    ) -> styri::Stepped<Server> {
        let mut next = state.clone();
        let mut out = Vec::new();
        transition(&mut next, facts, event, settings, &mut out);
        // an idle server that nothing holds has one timer: the newest
        let quiet = matches!(next.phase, Phase::Ready { .. }) && next.holds.is_empty();
        let touched = next.phase != state.phase
            || next.holds != state.holds
            || matches!(event, Event::Question(None));
        if quiet && touched {
            next.idle += 1;
            out.push(Decision::new(
                Action::ArmIdle {
                    number: next.idle,
                    after_ms: settings.idle_ms,
                },
                Reason::Idle {
                    after_ms: settings.idle_ms,
                },
            ));
        }
        (next, out)
    }
}

fn start(state: &mut State, why: Reason, out: &mut Vec<Decision>) {
    state.phase = Phase::Starting;
    state.wanted = false;
    out.push(Decision::new(Action::Start, why));
}

fn stop(state: &mut State, how: Stop, why: Reason, settings: &Settings, out: &mut Vec<Decision>) {
    state.phase = Phase::Stopping(how);
    out.push(Decision::new(Action::Stop, why.clone()));
    out.push(Decision::new(
        Action::ArmStopDeadline {
            after_ms: settings.stop_deadline_ms,
        },
        why,
    ));
}

/// The facts refuse the server.
fn refuse(state: &mut State, refusal: &Refusal, settings: &Settings, out: &mut Vec<Decision>) {
    match &state.phase {
        Phase::Starting | Phase::Loading(_) | Phase::Ready { .. } | Phase::Turn { .. } => stop(
            state,
            Stop::Refused(refusal.clone()),
            Reason::Refused(refusal.clone()),
            settings,
            out,
        ),
        // the user's stop stays the user's
        Phase::Stopping(Stop::User) | Phase::Off(Off::User) => {}
        Phase::Stopping(_) => state.phase = Phase::Stopping(Stop::Refused(refusal.clone())),
        Phase::Unasked
        | Phase::Off(_)
        | Phase::Refused(_)
        | Phase::TooLarge { .. }
        | Phase::Crashed { .. } => state.phase = Phase::Refused(refusal.clone()),
    }
}

fn transition(
    state: &mut State,
    facts: &Facts,
    event: &Event,
    settings: &Settings,
    out: &mut Vec<Decision>,
) {
    match event {
        Event::Question(Some(refusal)) => {
            if !matches!(
                state.phase,
                Phase::Off(Off::User) | Phase::Stopping(Stop::User)
            ) {
                state.wanted = true;
                refuse(state, refusal, settings, out);
            }
        }
        Event::Question(None) => match &state.phase {
            Phase::Unasked | Phase::Off(Off::NotAsked | Off::Idle) | Phase::Refused(_) => {
                start(state, Reason::Asked, out)
            }
            Phase::Stopping(how) if *how != Stop::User => state.wanted = true,
            _ => {}
        },
        // a fact alone starts nothing, and names nothing on a server that nobody asked for
        Event::Facts(Some(refusal)) => {
            if !matches!(state.phase, Phase::Unasked | Phase::Off(_)) {
                refuse(state, refusal, settings, out);
            }
        }
        Event::Facts(None) => match &state.phase {
            Phase::Refused(_) if state.wanted => start(state, Reason::Changed, out),
            Phase::Refused(_) => state.phase = Phase::Off(Off::NotAsked),
            Phase::Stopping(Stop::Refused(_)) => state.phase = Phase::Stopping(Stop::Restart),
            _ => {}
        },
        Event::Limit => {
            if matches!(state.phase, Phase::TooLarge { .. }) {
                state.mark = None;
                state.phase = Phase::Off(Off::NotAsked);
            }
        }
        Event::Loading(text) => {
            if matches!(
                state.phase,
                Phase::Starting | Phase::Loading(_) | Phase::Ready { .. }
            ) {
                state.phase = Phase::Loading(text.clone());
            }
        }
        Event::Ready => {
            if matches!(state.phase, Phase::Starting | Phase::Loading(_)) {
                state.phase = Phase::Ready { view: 0 };
            }
        }
        Event::Failed(why) => {
            if state.phase.runs() && !matches!(state.phase, Phase::Stopping(_)) {
                let refusal = Refusal::Failed { why: why.clone() };
                refuse(state, &refusal, settings, out);
            }
        }
        Event::Exited {
            log,
            killed_for_memory,
        } => exited(state, facts, log, *killed_for_memory, settings, out),
        Event::StartFailed(refusal) => match state.phase {
            Phase::Starting => state.phase = Phase::Refused(refusal.clone()),
            // it was told to stop while it started: no process comes, so this is its end
            Phase::Stopping(_) => exited(state, facts, "", None, settings, out),
            _ => {}
        },
        Event::TurnBegan(view) => {
            if matches!(state.phase, Phase::Ready { .. }) {
                state.phase = Phase::Turn { view: *view };
            }
        }
        Event::TurnEnded => {
            if let Phase::Turn { view } = state.phase {
                state.phase = Phase::Ready { view };
            }
        }
        Event::HighMark { peak, limit } => {
            if !state.phase.runs() || matches!(state.phase, Phase::Stopping(_)) {
                return;
            }
            let (peak, limit) = (*peak, *limit);
            let again = state
                .mark
                .is_some_and(|at| facts.now_ms.saturating_sub(at) < settings.window_ms);
            state.mark = Some(facts.now_ms);
            let (how, why) = if again {
                (
                    Stop::TooLarge { peak, limit },
                    Reason::TooLarge { peak, limit },
                )
            } else {
                (Stop::Mark, Reason::AboveMark { peak })
            };
            stop(state, how, why, settings, out);
        }
        Event::Hold(who, what) => {
            state.holds.insert((who.clone(), what.clone()));
        }
        Event::Release(who, what) => {
            state.holds.remove(&(who.clone(), what.clone()));
        }
        Event::Closed(who) => state.holds.retain(|(held, _)| held != who),
        Event::IdleFired(number) => {
            if *number == state.idle
                && state.holds.is_empty()
                && matches!(state.phase, Phase::Ready { .. })
            {
                let why = Reason::Idle {
                    after_ms: settings.idle_ms,
                };
                stop(state, Stop::Idle, why, settings, out);
            }
        }
        Event::StopDeadline => {
            if matches!(state.phase, Phase::Stopping(_)) {
                out.push(Decision::new(Action::Kill, Reason::Deadline));
            }
        }
        Event::UserStart(refusal) => {
            state.crashes.clear();
            state.mark = None;
            match refusal {
                Some(refusal) => {
                    if matches!(state.phase, Phase::Off(_)) {
                        state.phase = Phase::Off(Off::NotAsked);
                    }
                    if state.phase == Phase::Stopping(Stop::User) {
                        state.phase = Phase::Stopping(Stop::Restart);
                    }
                    state.wanted = true;
                    refuse(state, refusal, settings, out);
                }
                None => match &state.phase {
                    Phase::Stopping(_) => state.phase = Phase::Stopping(Stop::Restart),
                    phase if !phase.runs() => start(state, Reason::User, out),
                    _ => {}
                },
            }
        }
        Event::UserStop => {
            state.wanted = false;
            match &state.phase {
                Phase::Stopping(_) => state.phase = Phase::Stopping(Stop::User),
                phase if phase.runs() => stop(state, Stop::User, Reason::User, settings, out),
                _ => state.phase = Phase::Off(Off::User),
            }
        }
    }
}

/// The process is gone.
fn exited(
    state: &mut State,
    facts: &Facts,
    log: &str,
    killed_for_memory: Option<(u64, u64)>,
    settings: &Settings,
    out: &mut Vec<Decision>,
) {
    let how = match &state.phase {
        Phase::Stopping(how) => how.clone(),
        phase if !phase.runs() => return,
        _ => {
            if let Some((peak, limit)) = killed_for_memory {
                state.phase = Phase::TooLarge { peak, limit };
                return;
            }
            state
                .crashes
                .retain(|at| facts.now_ms.saturating_sub(*at) < settings.window_ms);
            state.crashes.push(facts.now_ms);
            let count = u32::try_from(state.crashes.len()).unwrap_or(u32::MAX);
            if count <= settings.restarts {
                start(state, Reason::Crash { count }, out);
            } else {
                state.phase = Phase::Crashed {
                    count,
                    log: log.to_string(),
                };
            }
            return;
        }
    };
    match how {
        Stop::Idle if state.wanted => start(state, Reason::Asked, out),
        Stop::Idle => state.phase = Phase::Off(Off::Idle),
        Stop::User => state.phase = Phase::Off(Off::User),
        Stop::Refused(refusal) => state.phase = Phase::Refused(refusal),
        Stop::Mark | Stop::Restart => start(state, Reason::Changed, out),
        Stop::TooLarge { peak, limit } => state.phase = Phase::TooLarge { peak, limit },
    }
}
