//! A collection from the hub's wire: `sja`'s windowed list (`total`/`from`, ids) applied as splices.

use std::sync::Arc;
use std::time::Duration;

use crate::engine::Engine;
use crate::list::List;
use crate::model::{Model, Obj};
use crate::ops::emit;
use crate::propagate::ALL;
use crate::rd::Wr;
use crate::splice::Splice;

/// What a reader that must start over does: send the hub a resync, hold it (one is outstanding, or the back-off
/// holds it), or stop (the breaker tripped).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resync {
    Send,
    Quiet,
    Broken,
}

/// This many resyncs sent within [`BREAK_WINDOW`] trip the breaker.
const BREAK_COUNT: usize = 3;
const BREAK_WINDOW: Duration = Duration::from_secs(10);
/// The hold after the first resync sent, and after each later one.
const BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

/// A remote collection's resync breaker (carried from `sja::rows`): the resyncs sent (on the engine's clock), whether
/// one is outstanding, and whether it tripped.
#[derive(Default)]
pub(crate) struct Breaker {
    sent: Vec<Duration>,
    outstanding: bool,
    broken: bool,
}

impl Breaker {
    fn ask(&mut self, now: Duration) -> Resync {
        if self.broken {
            return Resync::Broken;
        }
        if self.outstanding {
            return Resync::Quiet;
        }
        if let Some(last) = self.sent.last() {
            let hold = BACKOFF[usize::from(self.sent.len() > 1)];
            if now.saturating_sub(*last) < hold {
                return Resync::Quiet;
            }
        }
        self.sent.retain(|t| now.saturating_sub(*t) < BREAK_WINDOW);
        if self.sent.len() + 1 >= BREAK_COUNT {
            self.broken = true;
            return Resync::Broken;
        }
        self.sent.push(now);
        self.outstanding = true;
        Resync::Send
    }
}

/// L's reader must start over (a window that did not apply): whether to ask the hub now.
pub fn resync<T: Model>(e: &mut Engine, l: List<T>) -> Resync {
    let now = e.core.clock.now();
    let r = e.core.lists.borrow_mut()[l.model_ref().aux as usize]
        .breaker
        .ask(now);
    if r == Resync::Broken {
        tracing::warn!(
            "a remote list's resyncs tripped the breaker; it waits for its hub to start over"
        );
    }
    r
}

/// The hub answered L's resync (its reset arrived).
pub fn resynced<T: Model>(e: &mut Engine, l: List<T>) {
    e.core.lists.borrow_mut()[l.model_ref().aux as usize]
        .breaker
        .outstanding = false;
}

/// L's hub went, or the pair starts over: the old resyncs count no more, and the breaker closes.
pub fn forget<T: Model>(e: &mut Engine, l: List<T>) {
    e.core.lists.borrow_mut()[l.model_ref().aux as usize].breaker = Breaker::default();
}

/// Bind the hub's id ID to the object O, so lists that name ID reach it.
pub fn bind<T: Model>(w: &mut Wr, id: Arc<str>, o: Obj<T>) {
    w.e.core
        .wire_ids
        .borrow_mut()
        .insert(id, o.model_ref().cell);
}

/// Apply the hub's window MSG to L: the items that went are removed, the new ones inserted, the moved ones moved, and the
/// window's `total` and `from` taken. An id never bound is an error and nothing is applied (the reader resyncs).
pub fn apply<T: Model>(w: &mut Wr, l: List<T>, msg: &sja::model::List) -> villa::Result<()> {
    let core = &w.e.core;
    let new = {
        let ids = core.wire_ids.borrow();
        let mut new = Vec::with_capacity(msg.ids.len());
        for id in &msg.ids {
            match ids.get(id) {
                Some(c) => new.push(*c),
                None => {
                    return Err(villa::Error::new(
                        villa::Kind::NotFound,
                        format!("The list names `{id}`, which this view does not hold."),
                    ));
                }
            }
        }
        new
    };
    let r = l.model_ref();
    let changed = {
        let mut lists = core.lists.borrow_mut();
        let data = &mut lists[r.aux as usize];
        let total = msg.total.map(|t| t as u64);
        let moved = data.from != msg.from || data.total != total;
        data.from = msg.from;
        data.total = total;
        let spliced = emit(data, new);
        if moved && !spliced {
            // the window moved over the same items: readers start over at the new place
            let epoch = data.epoch;
            data.log_splice(Splice::Reset { total: 0, epoch });
        }
        moved || spliced
    };
    if changed {
        let mut g = core.g.borrow_mut();
        core.changed(&mut g, r.cell.idx, ALL);
    }
    Ok(())
}
