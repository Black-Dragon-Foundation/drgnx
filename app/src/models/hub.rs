//! The hub link as a cell: the one owner of what the documents know of the link. The UI thread writes it when the link
//! tells it that its state changed ([`crate::frame::App::poll_hub`]). The status bar, the start page and the Explorer
//! read it, and every word about the hub comes from [`Now::words`].

use tafl::{Engine, InstanceKey, Origin, State};

/// The link's state, with the failure that it still waits to recover from.
#[derive(Clone, Debug, PartialEq)]
pub struct Now {
    pub state: erindi::State,
    /// The last dial failure since the link was last ready: it stays while the link dials again, so what the page says
    /// of it stays until the hub answers.
    pub failed: Option<erindi::DialFailure>,
}

/// What the documents say of the link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    /// The status bar's segment, and its tone.
    pub segment: &'static str,
    pub tone: &'static str,
    /// Why the hub is away; empty when it answers, or is dialled for the first time.
    pub away: String,
}

impl Now {
    /// The state after STATE, when this was the state before.
    pub fn then(&self, state: erindi::State) -> Now {
        let failed = match &state {
            erindi::State::Connecting { .. } | erindi::State::Handshake { .. } => self.failed,
            other => other.failure(),
        };
        Now { state, failed }
    }

    pub fn words(&self) -> Words {
        use erindi::State as S;
        let lost = |why: &erindi::DialFailure| format!("Hub not connected: {why}.");
        let again = self.failed.as_ref();
        let (segment, tone) = match &self.state {
            S::Ready { .. } => ("hub", "ok"),
            S::Connecting { .. } | S::Handshake { .. } if again.is_none() => {
                ("hub connecting", "muted")
            }
            S::Connecting { .. } | S::Handshake { .. } | S::Backoff { .. } => {
                ("hub reconnecting", "warn")
            }
            S::GaveUp { .. } => ("hub down", "error"),
            S::Mismatch { .. } | S::Closed { .. } => ("no hub", "muted"),
        };
        let away = match &self.state {
            S::Backoff { why, .. } | S::GaveUp { why } => lost(why),
            S::Mismatch { ours, theirs, .. } => {
                format!("The hub is another build (hub {theirs}, editor {ours}): restart it.")
            }
            S::Closed { .. } => "The link to the hub is closed.".to_owned(),
            S::Connecting { .. } | S::Handshake { .. } => again.map(lost).unwrap_or_default(),
            S::Ready { .. } => String::new(),
        };
        Words {
            segment,
            tone,
            away,
        }
    }
}

/// The link's state, as the documents read it.
#[derive(Clone, Copy)]
pub struct Link {
    cell: State<Now>,
}

impl Link {
    /// The cell, holding STATE until the first message.
    pub fn new(e: &mut Engine, state: erindi::State) -> Link {
        let slab = e.slab(InstanceKey {
            doc: "hub".into(),
            path: std::sync::Arc::from(&[][..]),
        });
        let failed = state.failure();
        Link {
            cell: e.durable(slab, Now { state, failed }),
        }
    }

    /// The cell, to read inside a formula.
    pub fn cell(&self) -> State<Now> {
        self.cell
    }

    /// The link's state now.
    pub fn get(&self, e: &Engine) -> erindi::State {
        e.peek(self.cell).state
    }

    /// What the documents say of the link now.
    pub fn words(&self, e: &Engine) -> Words {
        e.peek(self.cell).words()
    }

    /// The one writer: the link says its state is STATE. True when the cell changed.
    pub fn set(&self, e: &mut Engine, state: erindi::State) -> bool {
        let before = e.peek(self.cell);
        let now = before.then(state);
        let changed = before != now;
        e.write(Origin::Model, |w| self.cell.set(w, now));
        changed
    }
}
