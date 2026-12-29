//! The pace of a disk pass (control-loops standard, inventory row R3): before each removal of steps 2 to 6, and between
//! the slices of a big tree, the pass asks [`step`] whether the disk is calm enough for the next slice. Pure: the IO
//! pressure comes from the runner's one look (the growth of the PSI `total` counter over a closed window, never
//! `avg10`), and the time comes in as `u64` ms. The pass (`sleipnir::sync::guard`) is the owner and the executor: on
//! [`Action::Go`] it removes one slice; on [`Action::Wait`] it waits for the next closed window, and at the re-read time
//! it asks the look for one more read (a pressure that falls sends no event).

pub use styri::Reason as Words;

/// What the pass knows when it asks: the IO full share of the last closed window (none: the machine has no PSI, or no
/// window closed yet) and the time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Facts {
    pub io_pct: Option<f64>,
    pub now_ms: u64,
}

/// When the pass started to wait for this slice; none while it does not wait. The pass holds it; [`step`] is its one
/// writer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub waiting_since_ms: Option<u64>,
}

/// What made the pass ask: a slice is ready, or a window closed (or its re-read time came) while it waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The next slice is ready to go.
    Slice,
    /// A window of the look closed, or the re-read time came, while the pass waits.
    Look,
}

/// The pace's limits: the disk policy's `pace-io` and `pace-max`, and the look's window (the time of one re-read).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub io_pct: f64,
    pub max_ms: u64,
    pub window_ms: u64,
}

/// What the pass does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Remove the next slice.
    Go,
    /// Wait for the next closed window; at AT_MS at the latest, ask the look for one more read.
    Wait { reread_at_ms: u64 },
}

/// Why, with its numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reason {
    /// The IO full share is under `pace-io`.
    Calm { io_pct: f64, target: f64 },
    /// The machine gave no IO pressure: the pass never waits for a quiet disk.
    NoPressure,
    /// The IO full share is at or over `pace-io`.
    Pressed { io_pct: f64, target: f64 },
    /// The pass waited `pace-max` for this slice: it goes, busy or not.
    WaitedOut { waited_ms: u64, max_ms: u64 },
}

impl styri::Reason for Reason {
    fn code(&self) -> &'static str {
        match self {
            Reason::Calm { .. } => "calm",
            Reason::NoPressure => "no-pressure",
            Reason::Pressed { .. } => "pressed",
            Reason::WaitedOut { .. } => "waited-out",
        }
    }

    fn words(&self) -> String {
        match self {
            Reason::Calm { io_pct, target } => {
                format!("IO full {io_pct:.1} % is under the pace target {target:.1} %")
            }
            Reason::NoPressure => {
                "this machine gives no IO pressure: a removal never waits for a quiet disk".into()
            }
            Reason::Pressed { io_pct, target } => {
                format!(
                    "IO full {io_pct:.1} % is at or over the pace target {target:.1} %: the removal waits"
                )
            }
            Reason::WaitedOut { waited_ms, max_ms } => format!(
                "the removal waited {:.1} s for a quiet disk, its limit is {:.1} s: it goes",
                *waited_ms as f64 / 1000.0,
                *max_ms as f64 / 1000.0
            ),
        }
    }
}

/// One action with its reason.
pub type Decision = styri::Decision<Action, Reason>;

/// The pace as a [`styri::Loop`].
pub struct Pace;

impl styri::Loop for Pace {
    type State = State;
    type Facts = Facts;
    type Event = Event;
    type Action = Action;
    type Reason = Reason;
    type Targets = ();
    type Settings = Settings;

    fn step(st: &State, f: &Facts, e: &Event, _t: &(), s: &Settings) -> (State, Vec<Decision>) {
        let (st, d) = step(st, f, e, s);
        (st, vec![d])
    }
}

/// The one decision for event E on facts F. The rules are the same for a new slice and for a look during a wait:
/// no pressure source goes at once; a wait of `max_ms` goes, busy or not; under the target goes; at or over it waits,
/// with its re-read one window later and never after the wait's limit, and the wait keeps the time it began.
pub fn step(st: &State, f: &Facts, _e: &Event, s: &Settings) -> (State, Decision) {
    let go = |reason| (State::default(), Decision::new(Action::Go, reason));
    let Some(io_pct) = f.io_pct else {
        return go(Reason::NoPressure);
    };
    let since = st.waiting_since_ms.unwrap_or(f.now_ms);
    let waited_ms = f.now_ms.saturating_sub(since);
    if waited_ms >= s.max_ms && (st.waiting_since_ms.is_some() || s.max_ms == 0) {
        return go(Reason::WaitedOut {
            waited_ms,
            max_ms: s.max_ms,
        });
    }
    if io_pct < s.io_pct {
        return go(Reason::Calm {
            io_pct,
            target: s.io_pct,
        });
    }
    let reread_at_ms = f
        .now_ms
        .saturating_add(s.window_ms)
        .min(since.saturating_add(s.max_ms));
    (
        State {
            waiting_since_ms: Some(since),
        },
        Decision::new(
            Action::Wait { reread_at_ms },
            Reason::Pressed {
                io_pct,
                target: s.io_pct,
            },
        ),
    )
}
