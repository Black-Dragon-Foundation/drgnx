//! What waits for the job store's writer (hub supervisor design, "S3b-2 stage 2": the ack gate). The owner decides in
//! memory and the writer thread commits what it decided; nothing the owner does outside the process (a frame to a runner,
//! the answer to an asker, what the job layer gets) leaves before the ack of the batch that holds the transition that
//! caused it. One [`Gate`] per queue holds those thunks in order, each bound to a batch number.
//!
//! A thunk made in a turn is first unbound; the turn's end numbers the turn's batch and binds every unbound thunk to that
//! number ([`Gate::bind`], `Store::written_in`: a turn that wrote nothing binds to a batch that may be acknowledged
//! already, and one whose batch a full store queue did not take binds to the number that the batch gets later).
//! [`Gate::take_ready`] gives the thunks whose batch is acknowledged, in order. A thunk never runs before one made earlier:
//! one session sends its frames in the order the owner decided them.

use super::*;
use std::collections::VecDeque;

/// What waits: run on the owner thread over the queue and its state, once the ack comes, with the owner thread's token.
pub(crate) type Thunk = Box<dyn FnOnce(&saman::Blocking, &Queue, &mut Core) + Send>;

#[derive(Default)]
pub(crate) struct Gate {
    items: std::sync::Mutex<VecDeque<(Option<u64>, Thunk)>>,
}

impl Gate {
    /// F waits for the ack of the batch the turn that makes it ends with.
    pub(crate) fn push(&self, f: Thunk) {
        let mut items = saman::lock(&self.items);
        items.push_back((None, f));
    }

    /// The turn ended and its batch is number SEQ: what waits unbound is bound to it.
    pub(crate) fn bind(&self, seq: u64) {
        for (after, _) in saman::lock(&self.items).iter_mut() {
            after.get_or_insert(seq);
        }
    }

    /// The thunks, in order, whose batch the writer has acknowledged (up to ACKED).
    pub(crate) fn take_ready(&self, acked: u64) -> Vec<Thunk> {
        let mut items = saman::lock(&self.items);
        let mut out = vec![];
        while items
            .front()
            .is_some_and(|(after, _)| after.is_some_and(|n| n <= acked))
        {
            if let Some((_, f)) = items.pop_front() {
                out.push(f);
            }
        }
        out
    }

    /// What a turn that did not end made is dropped (a panic): the asks in it get `Cancelled`.
    pub(crate) fn drop_unbound(&self) {
        let dropped: Vec<_> = {
            let mut items = saman::lock(&self.items);
            let mut keep = VecDeque::new();
            let mut gone = vec![];
            for (after, f) in items.drain(..) {
                if after.is_some() {
                    keep.push_back((after, f));
                } else {
                    gone.push(f);
                }
            }
            *items = keep;
            gone
        };
        drop(dropped);
    }

    /// Everything that waits is dropped (the writer failed, or the owner stops): each ask in it gets `Cancelled`.
    pub(crate) fn drop_all(&self) {
        let dropped: Vec<_> = {
            let mut items = saman::lock(&self.items);
            items.drain(..).collect()
        };
        drop(dropped);
    }

    /// The batch that the last thunk waits for.
    #[cfg(test)]
    pub(crate) fn last_bound(&self) -> Option<u64> {
        saman::lock(&self.items)
            .back()
            .and_then(|(after, _)| *after)
    }

    /// How many thunks wait.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        saman::lock(&self.items).len()
    }
}

impl Core {
    /// The turn ends: the open batch is numbered and sent, what the turn made is bound to it, and what the writer has
    /// acknowledged runs (and what that makes, until nothing more is ready).
    pub(super) fn end_turn(&mut self, b: &saman::Blocking, q: &Queue) {
        loop {
            Queue::publish_due(self);
            self.store.seal();
            self.gate.bind(self.store.written_in());
            self.store.publish_acked();
            let ready = self.gate.take_ready(self.store.acked());
            if ready.is_empty() {
                break;
            }
            for f in ready {
                f(b, q, self);
            }
        }
    }

    /// ANSWER to REPLY: at once when the call that made it wrote nothing (TOUCHED is the store's count before it), else
    /// when the batch that holds the write is acknowledged.
    pub(super) fn answer<R: Send + 'static>(
        &mut self,
        reply: tokio::sync::oneshot::Sender<R>,
        answer: R,
        touched: u64,
        what: &'static str,
    ) {
        if self.store.touched() == touched {
            saman::delivered(reply.send(answer), what);
        } else {
            self.gate.push(Box::new(move |_, _, _| {
                saman::delivered(reply.send(answer), what);
            }));
        }
    }
}
