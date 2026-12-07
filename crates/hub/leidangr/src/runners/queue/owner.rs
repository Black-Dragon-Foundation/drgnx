//! The queue's owner thread `runners-queue` (the owner-thread design; the pattern of urdr's writer, in `saman::owner`).
//!
//! Everything that changes the queue reaches the thread as a [`Msg`] in one mailbox: a tick, a runner's link event, a
//! job's submit, a restore. The thread takes a batch (one blocking take, then what is already queued: no timed wait),
//! stamps ONE `now` from the clock, applies each message in order, runs ONE tick when the batch needs one, answers the
//! submits, and hands the batch's effects to the job layer's task `exec:queue-out` as one [`Out`]. The thread never
//! spawns a task and never asks its own mailbox.
//!
//! Until every method of the queue is a message (the next batches), the state stays behind its mutex and the thread
//! takes it for each message; readers still take it briefly. The thread holds a [`Weak`] queue, upgraded for each batch.

use super::*;
use saman::owner::{Batch, Hold, Inbox, Phase};
use std::collections::HashSet;
use std::sync::atomic::Ordering;

/// What one batch gives the job layer, in the order the job layer carries it out: the checks that ended (their callbacks,
/// then [`Queue::told`]), the starts, the evictions, the outcomes. The wait hook's guards of the batch's messages are
/// in `holds`: drop them when the work is done.
pub struct Out {
    pub fx: Ticked,
    pub ends: Vec<runstav::methods::runners::CheckEnded>,
    pub holds: Vec<Hold>,
    /// What each job of `fx.starts` and `fx.evict` starts from (its `Pending`), read by the owner with the batch: the job
    /// layer never asks the queue for it.
    pub pending: HashMap<String, Value>,
}

/// Whether event EV changes a state a tick must look at: a log position and a clock reading never do.
fn needs_tick(ev: &LinkEvent) -> bool {
    !matches!(ev, LinkEvent::Logged { .. } | LinkEvent::Clock { .. })
}

/// Whether NEW says everything PREV did: the same attempt's log position, or the same runner's clock reading.
fn supersedes(prev: &LinkEvent, new: &LinkEvent) -> bool {
    match (prev, new) {
        (
            LinkEvent::Logged {
                runner: a, r: ra, ..
            },
            LinkEvent::Logged {
                runner: b, r: rb, ..
            },
        ) => a == b && ra.job == rb.job && ra.attempt == rb.attempt && ra.nonce == rb.nonce,
        (LinkEvent::Clock { runner: a, .. }, LinkEvent::Clock { runner: b, .. }) => a == b,
        _ => false,
    }
}

/// MSGS with each run of one attempt's `Logged` (or one runner's `Clock`) frames cut to its last: only the last position
/// counts, and a frame of another kind between two keeps both.
fn coalesce(msgs: Vec<Msg>) -> Vec<Msg> {
    let mut out: Vec<Msg> = Vec::with_capacity(msgs.len());
    for m in msgs {
        if let Msg::Link(new) = &m
            && let Some(Msg::Link(prev)) = out.last()
            && supersedes(prev, new)
        {
            out.pop();
        }
        out.push(m);
    }
    out
}

/// The thread's loop: batches until the queue is gone or a `Stop` comes.
pub(super) fn serve(weak: Weak<Queue>, mut inbox: Inbox<Msg>, out: mpsc::UnboundedSender<Out>) {
    // held until the restore has run
    let mut held: Vec<Msg> = vec![];
    let mut held_holds: Vec<Hold> = vec![];
    let mut restored = false;
    // the checks whose end the job layer has been given and has not acknowledged
    let mut sent: BTreeSet<String> = BTreeSet::new();
    while let Some(Batch {
        mut msgs,
        mut holds,
    }) = inbox.batch(BATCH)
    {
        let Some(q) = weak.upgrade() else { return };
        if !restored {
            let Some(at) = msgs.iter().position(|m| matches!(m, Msg::Restore { .. })) else {
                held.append(&mut msgs);
                held_holds.append(&mut holds);
                q.held.store(held.len(), Ordering::SeqCst);
                continue;
            };
            let restore = msgs.remove(at);
            let mut all = vec![restore];
            all.append(&mut held);
            all.append(&mut msgs);
            msgs = all;
            holds.append(&mut held_holds);
            restored = true;
            q.held.store(0, Ordering::SeqCst);
        }
        // a panic in one batch is logged and the thread goes on, as the poisoned lock did before it
        let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(&q, msgs, holds, &out, &mut sent)
        }));
        match went {
            Ok(true) => {}
            Ok(false) => return,
            Err(_) => {
                tracing::error!("runners: the queue's owner thread panicked in a batch");
                q.tick_pending.store(false, Ordering::SeqCst);
            }
        }
    }
}

/// One batch: its messages in order, one tick when it needs one, the submits answered, the effects to the job layer.
/// False once a `Stop` ended the thread.
fn run(
    q: &Arc<Queue>,
    msgs: Vec<Msg>,
    holds: Vec<Hold>,
    out: &mpsc::UnboundedSender<Out>,
    sent: &mut BTreeSet<String>,
) -> bool {
    let report = q.mail.report();
    let began = crate::clock::real_now();
    // one `now` for the whole batch
    let now = crate::clock::wall_secs() as u64;
    let mut fx = Ticked::default();
    let mut tick = false;
    let mut stop = false;
    let mut woken = false;
    let mut waiting: Vec<(String, core::SubmitReply)> = vec![];
    let mut restores = vec![];
    for m in coalesce(msgs) {
        match m {
            Msg::Tick => {
                q.tick_pending.store(false, Ordering::SeqCst);
                tick = true;
            }
            Msg::Link(ev) => {
                #[cfg(test)]
                q.watch.linked();
                tick |= needs_tick(&ev);
                let mut got = q.lock().handle(q, Msg::Link(ev), now);
                fx.outcomes.append(&mut got.outcomes);
                q.heard.notify_waiters();
            }
            Msg::Submit { s, reply } => match q.check_needs_on_owner(&s.spec) {
                Err(e) => {
                    saman::delivered(reply.send(Err(e.message().to_string())), "submit refusal");
                }
                Ok(()) => {
                    let id = s.id.clone();
                    q.enter_on_owner(*s, now);
                    waiting.push((id, reply));
                    tick = true;
                    woken = true;
                }
            },
            Msg::Ask(f) => f(q),
            Msg::Told(checks) => {
                for c in checks {
                    sent.remove(&c);
                    if let Err(e) = q.lock().store.told(&c) {
                        tracing::warn!(
                            "runners: check {c}: its end is not acknowledged: {}",
                            e.message()
                        );
                    }
                }
            }
            Msg::Restore { kept, alive, reply } => {
                q.restore_kept_on_owner(*kept);
                fx.outcomes
                    .append(&mut q.restart_on_owner(&|id| alive.contains(id), now));
                restores.push(reply);
                tick = true;
            }
            Msg::Stop => {
                stop = true;
                break;
            }
        }
    }
    let mut ends = vec![];
    if tick {
        report.set_phase(Phase::Tick);
        // the checks that ended since the last batch are told before this one's own work
        ends = q.untold_ends(sent);
        let mut t = q.lock().handle(q, Msg::Tick, now);
        fx.starts = std::mem::take(&mut t.starts);
        fx.outcomes.append(&mut t.outcomes);
        fx.evict = std::mem::take(&mut t.evict);
    }
    // each submit is answered with its own start, when this batch's tick placed it here; a reply nobody awaits any more
    // leaves the start to the job layer (it launches it, once)
    for (id, reply) in waiting {
        let own = fx.starts.iter().position(|s| *s == id);
        let slot = own.map(|_| q.slot(&id));
        match reply.send(Ok(slot)) {
            Ok(()) => {
                if let Some(at) = own {
                    fx.starts.remove(at);
                }
            }
            Err(Ok(Some(slot))) => slot.disarm(),
            Err(_) => {}
        }
    }
    if woken {
        q.wake_tick();
    }
    if !(fx.starts.is_empty() && fx.outcomes.is_empty() && fx.evict.is_empty() && ends.is_empty())
        || !holds.is_empty()
    {
        let pending = fx
            .starts
            .iter()
            .chain(fx.evict.iter())
            .filter_map(|id| Some((id.clone(), q.pending_on_owner(id)?)))
            .collect();
        saman::delivered(
            out.send(Out {
                fx,
                ends,
                holds,
                pending,
            }),
            "the queue's output",
        );
    }
    for r in restores {
        saman::delivered(r.send(()), "restore reply");
    }
    let took = began.elapsed();
    report.batch_took(u64::try_from(took.as_millis()).unwrap_or(u64::MAX));
    if took > Duration::from_millis(100) {
        tracing::warn!("runners: the queue's owner thread took {took:?} for a batch");
    }
    !stop
}

impl Queue {
    /// What each batch gives the job layer: taken once, by the task that carries it out.
    pub fn take_out(&self) -> Option<mpsc::UnboundedReceiver<Out>> {
        saman::lock(&self.out_rx).take()
    }

    /// A tick soon: one `Tick` in the mailbox, whoever asks while it waits.
    pub fn tick_soon(&self) {
        if !self.tick_pending.swap(true, Ordering::SeqCst) {
            self.mail.tell(Msg::Tick);
        }
    }

    /// A runner's link event EV to the owner. A log position or a clock reading takes a permit (a flood slows its
    /// sender); every other event goes with no permit, so a loss, a `bye` or a result never waits behind them.
    pub async fn send_link(&self, ev: LinkEvent) {
        if needs_tick(&ev) {
            self.mail.tell(Msg::Link(Box::new(ev)));
        } else if let Err(e) = self.mail.send(Msg::Link(Box::new(ev))).await {
            tracing::debug!("runners: a link event was dropped: {}", e.message());
        }
    }

    /// Job S enters the queue and is ticked with its batch: its own start (the slot to launch it with) when this
    /// machine admitted it at once, none when it waits, or why it may not enter (its needs).
    pub async fn submit_owned(
        self: &Arc<Self>,
        s: Submit,
    ) -> villa::Result<Result<Option<Slot>, String>> {
        self.mail
            .ask(|reply| Msg::Submit {
                s: Box::new(s),
                reply,
            })
            .await
    }

    /// The restart story: KEPT put back, the store's restart over the jobs ALIVE says still run here. Until it has run
    /// the owner holds every other message.
    pub async fn restore_owned(&self, kept: Kept, alive: HashSet<String>) -> villa::Result<()> {
        self.mail
            .ask(|reply| Msg::Restore {
                kept: Box::new(kept),
                alive,
                reply,
            })
            .await
    }

    /// F run on the owner thread, with its answer. F may use the queue's methods, never `ask` (an error there).
    pub async fn ask_owner<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Queue) -> R + Send + 'static,
    ) -> villa::Result<R> {
        self.mail
            .ask(|reply| {
                Msg::Ask(Box::new(move |q: &Queue| {
                    saman::delivered(reply.send(f(q)), "owner ask reply");
                }))
            })
            .await
    }

    /// F run on the owner thread, with no answer and no permit: a registration made where nothing can wait (at the hub's
    /// start, in a `Drop`).
    pub fn tell_owner(&self, f: impl FnOnce(&Queue) + Send + 'static) {
        self.mail.tell(Msg::Ask(Box::new(f)));
    }

    /// The job layer carried out the ends of CHECKS: the store acknowledges them.
    pub fn told(&self, checks: Vec<String>) {
        self.mail.tell(Msg::Told(checks));
    }

    /// How many messages wait in the mailbox.
    #[cfg(test)]
    pub(super) fn owner_depth(&self) -> usize {
        self.mail.report().now().depth
    }

    /// How many messages the owner holds until its restore has run.
    #[cfg(test)]
    pub(super) fn owner_held(&self) -> usize {
        self.held.load(Ordering::SeqCst)
    }

    /// How many link events the owner applied.
    #[cfg(test)]
    pub(super) fn owner_links(&self) -> u64 {
        self.watch.links_applied()
    }
}
