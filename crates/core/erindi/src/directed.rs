//! The editor channel: the requests the hub sends to the editor as events (pair writes, the agents' settings tools, and
//! the rest of the editor's feed), typed, in the order the hub sent them.
//!
//! The channel is live state with one writer: [`Channel::step`], on the I/O task. A request is handed to the receiver only
//! in `On`; the link that it came on goes with it, so the editor knows which connection to answer on.
//!
//! - `Off`: no connection, or the hub did not take the editor's `subscribe`.
//! - `Asked`: the connection is proven and `subscribe` is sent; its answer is not here.
//! - `On`: the hub took the `subscribe`: it sends requests on this link.
//!
//! A lost connection is `Off`. Each `Ready` sends `subscribe` again, after `bus/subscribe` and before every queued call.

use runstav::methods::pair::{PairApply, PairDrop, PairRead, PairReconcile};
use runstav::methods::settings::{Explain, Proposed};
use serde_json::Value;

/// One request of the hub's editor feed.
#[derive(Clone, Debug, PartialEq)]
pub enum Directed {
    /// `pair-apply`: a paired chat's write.
    PairApply(PairApply),
    /// `pair-read`: the buffer's text of a file.
    PairRead(PairRead),
    /// `pair-reconcile`: what became of a write whose answer did not come.
    PairReconcile(PairReconcile),
    /// `pair-drop`: drop every queued write of a session.
    PairDrop(PairDrop),
    /// `settings/proposed`: an agent's change under a grant.
    SettingsProposed(Proposed),
    /// `settings/explain`: an agent's `settings_get`.
    SettingsExplain(Explain),
    /// Any other event of the feed (or one whose data is not its method's shape), as the hub sent it.
    Other { event: String, data: Value },
}

/// A request and the link (the connection's number) it came on. The answer goes on the connection of that number; the
/// hub decides what an answer of an old link is worth.
#[derive(Clone, Debug, PartialEq)]
pub struct Arrived {
    pub link: u64,
    pub what: Directed,
}

impl Directed {
    /// EVENT with DATA as the typed request; one that is not its method's shape is `Other`, with a warning.
    pub(crate) fn decode(event: &str, data: &Value) -> Directed {
        fn typed<T: serde::de::DeserializeOwned>(
            event: &str,
            data: &Value,
            make: impl FnOnce(T) -> Directed,
        ) -> Directed {
            match serde_json::from_value::<T>(data.clone()) {
                Ok(t) => make(t),
                Err(e) => {
                    tracing::warn!("the hub's {event} is not its method's shape: {e}");
                    Directed::Other {
                        event: event.to_owned(),
                        data: data.clone(),
                    }
                }
            }
        }
        match event {
            "pair-apply" => typed(event, data, Directed::PairApply),
            "pair-read" => typed(event, data, Directed::PairRead),
            "pair-reconcile" => typed(event, data, Directed::PairReconcile),
            "pair-drop" => typed(event, data, Directed::PairDrop),
            "settings/proposed" => typed(event, data, Directed::SettingsProposed),
            "settings/explain" => typed(event, data, Directed::SettingsExplain),
            _ => Directed::Other {
                event: event.to_owned(),
                data: data.clone(),
            },
        }
    }
}

/// The editor channel's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Off,
    Asked { link: u64 },
    On { link: u64 },
}

/// What happens to the channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// The connection numbered LINK is proven.
    Ready { link: u64 },
    /// The answer of `subscribe` on LINK: OK when the hub took it.
    Answer { link: u64, ok: bool },
    /// The connection ended.
    Lost,
    /// A request arrived.
    Push,
}

/// What the I/O task does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    Nothing,
    /// Send `subscribe`.
    Subscribe,
    /// Hand the request to the receiver, as a request of LINK.
    Deliver {
        link: u64,
    },
    /// The request came outside `On`: it goes nowhere.
    Drop,
}

impl Channel {
    /// The one writer: INPUT moves the state, and says what to do.
    pub(crate) fn step(&mut self, input: Input) -> Act {
        match (*self, input) {
            (_, Input::Ready { link }) => {
                *self = Channel::Asked { link };
                Act::Subscribe
            }
            (Channel::Asked { link: asked }, Input::Answer { link, ok }) if asked == link => {
                *self = if ok {
                    Channel::On { link }
                } else {
                    Channel::Off
                };
                Act::Nothing
            }
            // an answer of an older link, or one that nobody asked for
            (_, Input::Answer { .. }) => Act::Nothing,
            (_, Input::Lost) => {
                *self = Channel::Off;
                Act::Nothing
            }
            (Channel::On { link }, Input::Push) => Act::Deliver { link },
            (_, Input::Push) => Act::Drop,
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (a model run over random inputs; no socket, no clock).
    use super::*;
    use proptest::prelude::*;

    #[derive(Clone, Copy, Debug)]
    enum Op {
        Ready,
        Lost,
        /// The answer of the newest link (`true`: the hub took it).
        Answer(bool),
        /// An answer of an older link.
        Stale(bool),
        Push,
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            Just(Op::Ready),
            Just(Op::Lost),
            any::<bool>().prop_map(Op::Answer),
            any::<bool>().prop_map(Op::Stale),
            Just(Op::Push),
        ]
    }

    proptest! {
        #[test]
        fn the_editor_channel_subscribes_once_per_ready(ops in proptest::collection::vec(op(), 0..80)) {
            let mut ch = Channel::Off;
            let (mut link, mut readies, mut subscribes) = (0u64, 0u32, 0u32);
            // the model: 0 off, 1 asked, 2 on (of the newest link)
            let mut model = 0u8;
            for op in ops {
                let act = match op {
                    Op::Ready => {
                        link += 1;
                        readies += 1;
                        model = 1;
                        ch.step(Input::Ready { link })
                    }
                    Op::Lost => {
                        model = 0;
                        ch.step(Input::Lost)
                    }
                    Op::Answer(ok) => {
                        if model == 1 {
                            model = if ok { 2 } else { 0 };
                        }
                        ch.step(Input::Answer { link, ok })
                    }
                    Op::Stale(ok) => ch.step(Input::Answer { link: link.saturating_sub(1), ok }),
                    Op::Push => ch.step(Input::Push),
                };
                match act {
                    Act::Subscribe => subscribes += 1,
                    Act::Deliver { link: on } => {
                        prop_assert_eq!(model, 2, "a request was delivered outside On");
                        prop_assert_eq!(on, link, "the request carries the link it came on");
                    }
                    Act::Nothing | Act::Drop => {}
                }
                if matches!(op, Op::Push) {
                    prop_assert_eq!(matches!(act, Act::Deliver { .. }), model == 2, "delivered exactly in On");
                }
            }
            prop_assert_eq!(subscribes, readies, "one subscribe per Ready");
        }
    }
}
