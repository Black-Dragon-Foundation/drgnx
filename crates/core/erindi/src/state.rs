//! The link's one state type. Every state but `Ready` carries what it waits on or why it ended, as a typed value, never a
//! sentence that may be missing; `Ready` carries what the hub said in its `hello`.

use runstav::methods::hub::HelloReply;
use std::fmt;
use stund::Instant;

/// Why a dial or a connection failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialFailure {
    /// There is no hub socket (no hub is running), or its folder is not there.
    NoSocket,
    /// The socket is there and the hub refused the connection, or its folder or cap failed the trust check.
    Refused,
    /// The hub did not prove that it holds the cap: nothing was sent to it.
    ProofMismatch,
    /// The hub speaks an older protocol than the editor needs (`hub`'s newest, `ours` the oldest the editor takes).
    ProtocolTooOld { hub: u32, ours: u32 },
    /// The hub did not answer the handshake in time.
    Stuck,
    /// The hub closed the connection.
    Eof,
}

impl fmt::Display for DialFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DialFailure::NoSocket => f.write_str("no hub is running"),
            DialFailure::Refused => f.write_str("the hub refused the connection"),
            DialFailure::ProofMismatch => {
                f.write_str("the hub did not prove that it holds the cap")
            }
            DialFailure::ProtocolTooOld { hub, ours } => {
                write!(f, "the hub speaks protocol {hub}, the editor needs {ours}")
            }
            DialFailure::Stuck => f.write_str("the hub did not answer in time"),
            DialFailure::Eof => f.write_str("the hub closed the connection"),
        }
    }
}

/// Why the link was closed for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// `Hub::stop`.
    ByUser,
    /// The `Hub` was dropped: the editor is ending.
    AppExit,
}

/// The link to the hub, as the editor sees it.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Dialling: the Nth try since the last good connection (0 is the first).
    Connecting { attempt: u32 },
    /// Connected; the challenge and the proofs are being exchanged. Nothing but the hello is sent.
    Handshake { attempt: u32 },
    /// Proven: calls go, and the followed stores' changes arrive.
    Ready { hello: Box<HelloReply> },
    /// Proven, but the hub is another build than the editor (`ours`, `theirs`: the build commits). Only `status`, `ping`
    /// and `restart` go; every other call is refused, and no event is subscribed. The editor shows why.
    Mismatch {
        ours: String,
        theirs: String,
        hello: Box<HelloReply>,
    },
    /// Waiting to dial again.
    Backoff { retry_at: Instant, why: DialFailure },
    /// Waited long enough: no more tries until `Hub::retry`.
    GaveUp { why: DialFailure },
    /// Ended for good.
    Closed { why: CloseReason },
}

impl State {
    /// Whether calls go now.
    pub fn is_ready(&self) -> bool {
        matches!(self, State::Ready { .. })
    }

    /// The failure this state waits on or gave up for, when it has one.
    pub fn failure(&self) -> Option<DialFailure> {
        match self {
            State::Backoff { why, .. } | State::GaveUp { why } => Some(*why),
            _ => None,
        }
    }
}
