//! A writable store's one state (store batch 6, step 6a): kept by its thread, the one writer, through [`Track::transition`];
//! every handle reads it ([`crate::Handle::state`]). It is not stored: a restart opens the file again (the lease, the
//! schema, `Ready`), and every write that was answered as written is in the file (the answer comes after `COMMIT`).

use tokio::sync::watch;

/// Why a store is open and does not take writes now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotReady {
    /// The file at the path cannot be opened (it is gone, or its folder is not there), with why (the lease's or the
    /// open's error): the next group opens it again.
    Missing(String),
    /// Another file stands at the path (another `(dev, inode)`): the group that saw it was refused, and the store opened
    /// the new file (or waits for the next group, when that open failed).
    Replaced,
    /// The owner's opening rule answered "not ready" with this text: the next group runs the rule again.
    Refused(String),
}

/// Why a store ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// Its owner closed it.
    Closed,
    /// A group failed in [`crate::writes::OnFail::EndStore`]: what failed. The owner opens the store again.
    Failed(String),
    /// A group in [`crate::writes::OnFail::EndStore`] found another file, or none, at the path: what happened to which path.
    /// The store has touched neither file. Its owner does not open the store again by itself: the file that is there now
    /// is not the one it wrote.
    FileChanged(String),
    /// Its thread panicked outside a request.
    Panicked,
    /// Its close was `Stuck`, and its thread ended later with no end of its own (no `Closed`, no panic): the join after
    /// the forced end gives this. It is not a panic.
    StuckClose,
}

/// A store's state. Every state but `Ready` carries its reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreState {
    /// The thread opens the file.
    Opening,
    NotReady(NotReady),
    Ready,
    /// The close's bound passed while the thread ran CALL (its place) since SINCE ms of the store's life: the thread is
    /// left; the hub's stop forces its end.
    Stuck {
        since_ms: u64,
        call: String,
    },
    Ended(End),
}

impl StoreState {
    /// Its name in `status.stores[]`.
    pub fn name(&self) -> &'static str {
        match self {
            StoreState::Opening => "opening",
            StoreState::NotReady(NotReady::Missing(_)) => "missing",
            StoreState::NotReady(NotReady::Replaced) => "replaced",
            StoreState::NotReady(NotReady::Refused(_)) => "not-ready",
            StoreState::Ready => "ready",
            StoreState::Stuck { .. } => "stuck",
            StoreState::Ended(End::Closed) => "closed",
            StoreState::Ended(End::Failed(_)) => "failed",
            StoreState::Ended(End::FileChanged(_)) => "file-changed",
            StoreState::Ended(End::Panicked) => "panicked",
            StoreState::Ended(End::StuckClose) => "stuck-close",
        }
    }

    /// Whether it is an end: no state follows it.
    pub fn is_end(&self) -> bool {
        matches!(self, StoreState::Ended(_))
    }
}

/// The inputs of the state.
#[derive(Clone, Debug)]
pub(crate) enum Input {
    /// The open of the file ended: whether it is open.
    Opened(Result<(), NotReady>),
    /// A group ended: whether it failed in `EndStore` (what failed).
    Grouped(Option<String>),
    /// The group saw another file, or none, at the path.
    FileChanged(NotReady),
    /// The same in `EndStore`: what happened to which path.
    EndedByFile(String),
    /// The owner's opening rule failed for good (the reason).
    OpenFailed(String),
    /// The owner closed the store.
    Closed,
    /// The close's bound passed while the thread ran CALL.
    Stuck { since_ms: u64, call: String },
    /// The thread panicked outside a request.
    Panicked,
    /// The join after a stuck close found the thread ended with no end of its own.
    JoinedStuck,
}

/// The state's one transition: the store's thread holds it, and the store's close holds a clone for the two inputs that
/// the thread cannot give (`Stuck`: it runs a call; `Panicked`: it is gone); handles hold its receiver.
#[derive(Clone)]
pub(crate) struct Track(std::sync::Arc<watch::Sender<StoreState>>);

impl Track {
    pub(crate) fn new() -> (Track, watch::Receiver<StoreState>) {
        let (tx, rx) = watch::channel(StoreState::Opening);
        (Track(std::sync::Arc::new(tx)), rx)
    }

    /// The state now.
    pub(crate) fn now(&self) -> StoreState {
        self.0.borrow().clone()
    }

    /// The one transition: an end stays an end, a stuck store only ends.
    pub(crate) fn transition(&self, input: Input) {
        self.0.send_if_modified(|s| {
            let next = next(s, input);
            let moved = *s != next;
            *s = next;
            moved
        });
    }
}

/// The state after INPUT in state S.
pub(crate) fn next(s: &StoreState, input: Input) -> StoreState {
    match (s, input) {
        (StoreState::Ended(e), _) => StoreState::Ended(e.clone()),
        (_, Input::Panicked) => StoreState::Ended(End::Panicked),
        (_, Input::Closed) => StoreState::Ended(End::Closed),
        (_, Input::JoinedStuck) => StoreState::Ended(End::StuckClose),
        (StoreState::Stuck { since_ms, call }, _) => StoreState::Stuck {
            since_ms: *since_ms,
            call: call.clone(),
        },
        (_, Input::Stuck { since_ms, call }) => StoreState::Stuck { since_ms, call },
        (_, Input::Opened(Ok(()))) => StoreState::Ready,
        (_, Input::Opened(Err(why))) | (_, Input::FileChanged(why)) => StoreState::NotReady(why),
        (_, Input::Grouped(Some(what))) | (_, Input::OpenFailed(what)) => {
            StoreState::Ended(End::Failed(what))
        }
        (_, Input::EndedByFile(what)) => StoreState::Ended(End::FileChanged(what)),
        (s, Input::Grouped(None)) => s.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn any_input() -> impl Strategy<Value = Input> {
        prop_oneof![
            Just(Input::Opened(Ok(()))),
            Just(Input::Opened(Err(NotReady::Missing("no folder".into())))),
            Just(Input::Grouped(None)),
            Just(Input::Grouped(Some("a failed group".into()))),
            Just(Input::FileChanged(NotReady::Replaced)),
            Just(Input::EndedByFile("the file was moved".into())),
            Just(Input::Opened(Err(NotReady::Refused("not yet".into())))),
            Just(Input::OpenFailed("a rule failed".into())),
            Just(Input::Closed),
            Just(Input::Stuck {
                since_ms: 7,
                call: "here".into()
            }),
            Just(Input::Panicked),
            Just(Input::JoinedStuck),
        ]
    }

    proptest! {
        // every state but `Ready` has its reason, an end stays an end, and a close ends the store from every state
        #[test]
        fn an_end_stays_and_a_close_ends_from_every_state(inputs in proptest::collection::vec(any_input(), 0..24)) {
            let mut s = StoreState::Opening;
            let mut ended = None;
            for i in inputs {
                s = next(&s, i);
                if let Some(e) = &ended {
                    prop_assert_eq!(&s, e);
                }
                if s.is_end() {
                    ended = Some(s.clone());
                }
                let closed = next(&s, Input::Closed);
                prop_assert!(closed.is_end());
            }
        }
    }
}
