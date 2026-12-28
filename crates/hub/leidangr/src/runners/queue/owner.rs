//! The queue's owner thread `runners-queue` (the owner-thread design; the pattern of urdr's writer, in `saman::owner`).
//!
//! Everything that changes the queue reaches the thread as a [`Msg`] in one mailbox: a tick, a runner's link event, a
//! job's submit, a restore. The thread takes a batch (one blocking take, then what is already queued: no timed wait),
//! stamps ONE `now` from the clock, applies each message in order, runs ONE tick when the batch needs one, answers the
//! submits, and hands the batch's effects to the job layer's task `exec:queue-out` as one [`Out`]. The thread never
//! spawns a task and never asks its own mailbox.
//!
//! The state ([`Core`]) is the thread's alone: it is a local of [`serve`], and every message that needs it gets it as an
//! argument. There is no lock on it. The thread holds the queue itself, so no last handle ever drops on this thread: the
//! queue ends only through [`Queue::stop`], which joins the thread and with it the job store's writer.

use super::wake::Wake;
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
    pub(crate) pending: HashMap<String, crate::exec::Pending>,
    /// A panic made the owner build its state again from the job store ([`Queue::rebuild`]): the job layer runs the
    /// restart story now (`Queue::restore_owned`, with the jobs whose units live), and until it has run the owner holds
    /// every other message.
    pub rebuilt: bool,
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

/// How many rebuilds the owner makes in a minute before it stops.
pub(super) const REBUILDS_PER_MINUTE: usize = 3;

/// The exit code of the forced end when no hub set one ([`Queue::set_forced_end`]): `EX_SOFTWARE`.
pub const FORCED_EXIT: i32 = 70;

/// The rebuilds of the last minute, as offsets on the hub's clock from the thread's start.
#[derive(Default)]
pub(super) struct RebuildLimit {
    at: Vec<Duration>,
}

impl RebuildLimit {
    /// Whether a rebuild at AT may go on: at most CAP rebuilds in the minute that ends at AT.
    pub(super) fn allow(&mut self, at: Duration, cap: usize) -> bool {
        self.at
            .retain(|t| at.saturating_sub(*t) < Duration::from_secs(60));
        if self.at.len() >= cap {
            return false;
        }
        self.at.push(at);
        true
    }
}

/// The thread's loop and its end: the batches until a `Stop` comes (or the store cannot go on), then the job store's
/// writer ended and joined. What it gives is the writer's end, the proof the file is free ([`jb::Ended`]); none when the
/// writer is stuck past its bound (the forced end took the process) or the store has no file.
pub(super) fn serve(
    b: &saman::Blocking,
    q: Arc<Queue>,
    inbox: Inbox<Msg>,
    out: mpsc::UnboundedSender<Out>,
    mut core: Core,
) -> Option<jb::Ended> {
    {
        // the owner answers the runners and the user: no call that waits runs on it (prevention B; the file work goes to
        // the queue's file thread). The close below may wait: it is the thread's end, after the last answer
        let _plane = saman::plane::enter("runners-queue");
        batches(b, &q, inbox, out, &mut core);
    }
    // a no-op for a writer that ended in the stop's batch
    core.store.close(b, jb::CLOSE_BOUND);
    core.store.ended()
}

/// The thread's loop: batches until a `Stop` comes.
fn batches(
    b: &saman::Blocking,
    q: &Arc<Queue>,
    mut inbox: Inbox<Msg>,
    out: mpsc::UnboundedSender<Out>,
    core: &mut Core,
) {
    // held until the restore has run (`Core::restored`)
    let mut held: Vec<Msg> = vec![];
    let mut held_holds: Vec<Hold> = vec![];
    // the checks whose end the job layer has been given and has not acknowledged
    let mut sent: BTreeSet<String> = BTreeSet::new();
    let (base, mut limit) = (crate::clock::now(), RebuildLimit::default());
    while let Some(Batch {
        mut msgs,
        mut holds,
    }) = inbox.batch(BATCH)
    {
        // a test may free the owner from its steps ([`Queue::free_run`]) while it runs
        #[cfg(any(test, feature = "test-support"))]
        let step = q.step.load(Ordering::SeqCst);
        #[cfg(not(any(test, feature = "test-support")))]
        let step = false;
        if !core.restored {
            // a stop needs no restore: what is held is dropped, and each ask in it gets `Cancelled`
            if msgs.iter().any(|m| matches!(m, Msg::Stop)) {
                return;
            }
            // a setup, and the writer's ack that its answer waits for, run at once, in their order; the rest waits for the
            // restore
            let (mut setups, mut rest): (Vec<Msg>, Vec<Msg>) =
                msgs.drain(..).partition(|m| m.before_restore(step));
            let Some(at) = rest.iter().position(|m| matches!(m, Msg::Restore { .. })) else {
                held.append(&mut rest);
                held_holds.append(&mut holds);
                q.held.store(held.len(), Ordering::SeqCst);
                if setups.is_empty() {
                    continue;
                }
                let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(b, q, &mut *core, setups, vec![], &out, &mut sent)
                }));
                match went {
                    Err(p) => {
                        let text = q.note_panic(p.as_ref());
                        tracing::error!(
                            "runners: a setup of the queue's owner thread panicked: {text}"
                        );
                    }
                    Ok(false) => return,
                    Ok(true) => {}
                }
                continue;
            };
            let restore = rest.remove(at);
            let mut all = vec![];
            all.append(&mut setups);
            all.push(restore);
            all.append(&mut held);
            all.append(&mut rest);
            msgs = all;
            holds.append(&mut held_holds);
            core.restored = true;
            q.held.store(0, Ordering::SeqCst);
        }
        // a panic in one batch: the asker of its message gets an error (its reply is dropped), the state is built again
        // from the job store, and the owner holds every message until the restart story has run again. No running job
        // ends: the job layer says which units live.
        let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(b, q, &mut *core, msgs, holds, &out, &mut sent)
        }));
        match went {
            Ok(true) => {}
            Ok(false) => return,
            Err(p) => {
                let text = q.note_panic(p.as_ref());
                tracing::error!(
                    "runners: the queue's owner thread panicked in a batch ({text}): rebuilding from the job store"
                );
                if !limit.allow(base.elapsed(), q.rebuild_cap()) {
                    q.goes_down(format!(
                        "the queue's owner thread panicked {} times in a minute, the last time with: {text}. `drgnx stop` and `drgnx ensure` start it again",
                        q.rebuild_cap() + 1
                    ));
                    return;
                }
                q.tick_pending.store(false, Ordering::SeqCst);
                // a panic in the rebuild itself leaves the old state: the owner stays up
                let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    q.rebuild(b, &mut *core)
                }));
                if built.is_err() {
                    tracing::error!(
                        "runners: the queue's rebuild panicked; the queue keeps its state"
                    );
                }
                if matches!(built, Ok(false)) {
                    // the store did not open again, and the old connection is gone: there is nothing to keep serving
                    return;
                }
                if built.unwrap_or(false) {
                    // the fresh state waits for the restart story again
                    core.restored = false;
                    held.clear();
                    held_holds.clear();
                    q.held.store(0, Ordering::SeqCst);
                    // every end of a check is told again: the job layer's acknowledgements of the old state are void
                    sent.clear();
                    // after every output of the old state (the same file thread, in order)
                    let out = out.clone();
                    q.files.run(Box::new(move |_b| {
                        saman::delivered(
                            out.send(Out {
                                fx: Ticked::default(),
                                ends: vec![],
                                holds: vec![],
                                pending: HashMap::new(),
                                rebuilt: true,
                            }),
                            "the queue's rebuild",
                        );
                    }));
                }
            }
        }
    }
}

/// The words of `StoreTooSlow`: an ask that waited `jobs.sizing.store.ask-bound-s` for the ack of its batch.
pub const STORE_TOO_SLOW: &str =
    "the job store is too slow: the answer waits for its write to jobs.db";

/// ASK's answer, or a `timeout` error once the owner made NO PROGRESS for BOUND (`jobs.sizing.store.ask-bound-s`) on the clock `stund` has
/// installed (the hub's, virtual in its tests; a unit test's `stund::Manual`), else the system's. Progress is a message
/// that the owner ended ([`kinds::Kinds::ended`]): an owner that works through its messages keeps the ask waiting, as the
/// bound is on silence, not on the whole time. The error names what the owner is busy with ([`owner_busy`]), or is
/// [`STORE_TOO_SLOW`] when the owner was idle for most of the bound and the answer waits for the writer's ack. The ask's
/// transition stays in its batch: the same request asked again finds its first outcome.
/// The wait is on the heap: every method of the hub awaits an ask, and a timer beside each would grow their futures past
/// a small stack.
fn acked_within<'a, R: 'a>(
    kinds: &'a kinds::Kinds,
    bound: std::time::Duration,
    ask: impl std::future::Future<Output = villa::Result<R>> + Send + 'a,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = villa::Result<R>> + Send + 'a>> {
    Box::pin(async move {
        let mut ask = Box::pin(ask);
        let mut seen = kinds.ended();
        loop {
            match stund::timeout(bound, &mut ask).await {
                Ok(answer) => return answer,
                Err(_) => {
                    let now = kinds.ended();
                    if now == seen {
                        return Err(owner_busy(kinds, bound));
                    }
                    // the owner ended messages in this window: it works, and the silence starts again
                    seen = now;
                }
            }
        }
    })
}

/// What an ask that the owner did not answer in its bound says: a `timeout` error that names the message the owner is in,
/// and for how long, or [`STORE_TOO_SLOW`] when that message is not the reason of the silence: the owner waits for one, or
/// it took this one in the later half of the bound (the answer waits for the writer).
fn owner_busy(kinds: &kinds::Kinds, bound: std::time::Duration) -> villa::Error {
    match kinds.in_hand() {
        Some((kind, took)) if took >= bound / 2 => villa::Error::timeout(format!(
            "the queue's owner made no progress for {} s: it is busy with a `{kind}` message for {} s",
            bound.as_secs(),
            took.as_secs()
        )),
        _ => store_too_slow(),
    }
}

/// `StoreTooSlow`: a `timeout` error with [`STORE_TOO_SLOW`], whichever wait reached the bound.
fn store_too_slow() -> villa::Error {
    villa::Error::timeout(STORE_TOO_SLOW)
}

/// One batch: its messages in order, one tick when it needs one, the submits answered, the effects to the job layer.
/// False once a `Stop` ended the thread.
fn run(
    b: &saman::Blocking,
    q: &Arc<Queue>,
    core: &mut Core,
    msgs: Vec<Msg>,
    holds: Vec<Hold>,
    out: &mpsc::UnboundedSender<Out>,
    sent: &mut BTreeSet<String>,
) -> bool {
    let report = q.mail.report();
    let began = crate::clock::now();
    // the thread's own time, for the warning of a slow batch: real, as each message's is (a virtual clock that a test
    // moves during the batch is no time the thread took; the idle minute's flake, gate c53-all). The report's batch time
    // stays on the hub's clock, as the owner watchdog reads it.
    let began_real = crate::clock::real_now();
    // one `now` for the whole batch
    let now = q.now_secs();
    let mut fx = Ticked::default();
    let mut stop = false;
    let mut waiting: Vec<(String, core::SubmitReply)> = vec![];
    #[cfg(any(test, feature = "test-support"))]
    let mut settles: Vec<(
        super::hand::Upto,
        tokio::sync::oneshot::Sender<Vec<Outcome>>,
    )> = vec![];
    // a hand-fed queue passes only for a message that drives it ([`Queue::step`]); the hub's owner for each batch
    let stepping = q.stepping();
    let mut driven = !stepping;
    let mut restores = vec![];
    // what this batch spent on each kind of message, for the warning of a slow batch
    let mut spent: std::collections::BTreeMap<String, kinds::Spent> = Default::default();
    for m in coalesce(msgs) {
        let kind = kind_of(&m);
        q.kinds.begin(&kind);
        let began_msg = crate::clock::real_now();
        match m {
            Msg::Tick => {
                q.tick_pending.store(false, Ordering::SeqCst);
                core.wake = core.wake.or(Wake::BOTH);
                driven = true;
            }
            // the clock reached the deadline that was published: the pass and a placement
            Msg::Due => {
                core.wake = core.wake.or(Wake::BOTH);
                driven = true;
            }
            // the use of the local jobs is read; what the ladder decides is carried out with this batch
            Msg::Sample => {
                driven = true;
                let mut got = q.sample_in(b, core, now);
                fx.starts.append(&mut got.starts);
                fx.outcomes.append(&mut got.outcomes);
                fx.evict.append(&mut got.evict);
            }
            Msg::Link(ev) => {
                #[cfg(test)]
                q.watch.linked();
                let lost = LinkEvent::ends_link(&ev);
                let mut got = core.handle(b, q, Msg::Link(ev), now);
                if stepping {
                    // answered to the test that settles (it reads it as the answer of its feed), in this batch or a later one
                    #[cfg(any(test, feature = "test-support"))]
                    core.taken.append(&mut got.outcomes);
                } else {
                    fx.outcomes.append(&mut got.outcomes);
                }
                q.announce_link(lost);
            }
            Msg::Submit { s, request, reply } => {
                if let Some(first) = request.as_ref().and_then(|r| core.store.made_by(r)) {
                    let first = first
                        .map(Submitted::Before)
                        .map_err(|e| e.message().to_string());
                    // it waits for the batch of the first, as every answer does
                    core.gate.push(Box::new(move |_, _, _| {
                        saman::delivered(
                            reply.send(first),
                            "submit answer of a request made before",
                        );
                    }));
                } else {
                    match Queue::check_kind(&s.spec)
                        .and_then(|()| q.check_needs_in(b, core, &s.spec))
                    {
                        Err(e) => {
                            saman::delivered(
                                reply.send(Err(e.message().to_string())),
                                "submit refusal",
                            );
                        }
                        Ok(()) => {
                            let id = s.id.clone();
                            q.enter_once_in(b, core, *s, request.as_ref(), now);
                            #[cfg(test)]
                            if q.panic_after_submit.swap(false, Ordering::SeqCst) {
                                panic!("a test panic after a submit entered the store");
                            }
                            waiting.push((id, reply));
                            core.wake = core.wake.or(Wake::BOTH);
                        }
                    }
                }
            }
            // an ask that changed what placement reads asks for a pass; one that only read does not
            Msg::Ask(f) | Msg::Setup(f) => core.around(|core| f(b, q, core)),
            Msg::FileDone { what, then } => {
                tracing::trace!("runners: file work done: {what}");
                // the second transition is the owner's: its outcomes go out with this batch, after its ack
                core.around(|core| fx.outcomes.append(&mut then(b, q, core)));
            }
            #[cfg(any(test, feature = "test-support"))]
            Msg::Settle(upto, reply) => {
                driven |= upto == super::hand::Upto::Pass;
                settles.push((upto, reply));
            }
            Msg::Told(checks) => {
                for c in checks {
                    sent.remove(&c);
                    if let Err(e) = core.store.told(&c) {
                        tracing::warn!(
                            "runners: check {c}: its end is not acknowledged: {}",
                            e.message()
                        );
                    }
                }
            }
            Msg::Restore { kept, alive, reply } => {
                q.restore_kept_in(core, *kept);
                let found = alive.found(b);
                fx.outcomes.append(&mut q.restart_in(b, core, &*found, now));
                Queue::publish_disk_limits(core, now);
                // the jobs here that still run after the restart: their processes were adopted
                let adopted: HashSet<String> = core
                    .store
                    .live_all()
                    .into_iter()
                    .filter(|j| {
                        matches!(
                            j.phase,
                            jb::Phase::Running {
                                site: jb::Site::Local,
                                ..
                            } | jb::Phase::Frozen {
                                site: jb::Site::Local,
                                ..
                            } | jb::Phase::Stopping {
                                site: jb::Site::Local,
                                ..
                            }
                        )
                    })
                    .map(|j| j.id.clone())
                    .collect();
                restores.push((reply, adopted));
                core.wake = core.wake.or(Wake::BOTH);
                driven = true;
            }
            Msg::Acked => {
                // cleared before the reading: an ack that comes after it sends another message
                q.ack_pending.store(false, Ordering::SeqCst);
                if let Some(why) = core.store.failure() {
                    // nothing after the last ack is on the disk: no promise made on it is kept, and every ask that waits
                    // for it gets an error with the reason; the next owner reads the file as it is
                    q.goes_down(format!("the job store ended: {why}"));
                    core.gate.drop_all();
                    return false;
                }
                // a tree does not compile: the other stages of its check stop now, not at the next event
                if core.store.has_early_stops() {
                    core.wake = core.wake.or(Wake::BOTH);
                }
                // the writer computed another number of disk jobs for a machine: what waits for it is placed again
                if core.disk_limit.take_moved() {
                    core.wake = core.wake.or(Wake::BOTH);
                }
                // the writer caught up: what its lag held back is placed
                if core.behind_hold
                    && !core
                        .store
                        .behind()
                        .holds_starts(true, &core.settings_of(LOCAL, None).store)
                {
                    core.wake = core.wake.or(Wake::BOTH);
                }
            }
            Msg::Stop => {
                stop = true;
                break;
            }
        }
        // the turn of this message ends: its batch is sent and what it made waits for the ack of it
        core.end_turn(b, q);
        spend(q, &mut spent, kind, began_msg.elapsed());
    }
    let mut ends = vec![];
    // the owner ends: no tick. A submit that entered the store is answered "it waits", as the store holds it (a restart
    // takes it up): `Cancelled` would tell its asker the job does not exist
    if stop {
        core.wake = Wake::NONE;
        for (_, reply) in waiting.drain(..) {
            // the store holds it as far as the owner decided: the answer waits for the ack like any other
            core.gate.push(Box::new(move |_, _, _| {
                let waits = Ok(Submitted::New(None));
                saman::delivered(reply.send(waits), "submit answer at the stop");
            }));
        }
    }
    if core.wake.any() && driven && (core.restored || stepping) {
        report.set_phase(Phase::Tick);
        q.kinds.begin("tick");
        let began_tick = crate::clock::real_now();
        // the checks that ended since the last batch are told before this one's own work
        ends = q.untold_ends(b, core, sent);
        // and the stages of a tree that does not compile stop before this turn could place them
        q.stop_early(b, core, now);
        let mut t = core.pass(b, q, now);
        fx.starts = std::mem::take(&mut t.starts);
        fx.outcomes.append(&mut t.outcomes);
        fx.evict = std::mem::take(&mut t.evict);
        spend(q, &mut spent, "tick".to_string(), began_tick.elapsed());
    }
    // each submit is answered with its own start, when this batch's tick placed it here; a reply nobody awaits any more
    // leaves the start to the job layer (it launches it, once)
    // (the answer goes after the ack of the batch that holds the job; a reply nobody awaits then gives the start to the job
    // layer in an `Out` of its own)
    for (id, reply) in waiting {
        let own = fx.starts.iter().position(|s| *s == id);
        let slot = own.map(|_| q.slot(&id));
        let mut pending = HashMap::new();
        if let Some(at) = own {
            fx.starts.remove(at);
            if let Some(p) = q.pending_in(core, &id) {
                pending.insert(id.clone(), p);
            }
        }
        let out = out.clone();
        core.gate.push(Box::new(move |_, q, _| {
            match reply.send(Ok(Submitted::New(slot))) {
                Ok(()) => {}
                Err(Ok(Submitted::New(Some(slot)))) => {
                    slot.disarm();
                    let made = Out {
                        fx: Ticked {
                            starts: vec![id],
                            ..Ticked::default()
                        },
                        ends: vec![],
                        holds: vec![],
                        pending,
                        rebuilt: false,
                    };
                    // every output goes through the file thread, in order
                    q.files.run(Box::new(move |_b| {
                        saman::delivered(out.send(made), "the queue's output");
                    }));
                }
                Err(_) => {}
            }
        }));
    }
    if !(fx.starts.is_empty() && fx.outcomes.is_empty() && fx.evict.is_empty() && ends.is_empty())
        || !holds.is_empty()
    {
        let pending = fx
            .starts
            .iter()
            .chain(fx.evict.iter())
            .filter_map(|id| Some((id.clone(), q.pending_in(core, id)?)))
            .collect();
        let made = Out {
            fx,
            ends,
            holds,
            pending,
            rebuilt: false,
        };
        // what the job layer gets is carried out after the ack of what it follows, and after the file work decided before
        // it (one file thread, in order): the job layer never reads a file the hub has not written yet
        let out = out.clone();
        core.gate.push(Box::new(move |_, q, _| {
            q.files.run(Box::new(move |_b| {
                saman::delivered(out.send(made), "the queue's output");
            }));
        }));
    }
    // a test's settle with a pass is answered after everything this batch made: the output goes through the same file
    // thread, in order
    #[cfg(any(test, feature = "test-support"))]
    for (upto, reply) in settles {
        let mine = std::mem::take(&mut core.taken);
        if upto != super::hand::Upto::Taken {
            core.gate.push(Box::new(move |_, q, _| {
                q.files.run(Box::new(move |_b| {
                    saman::delivered(reply.send(mine), "a test's settle");
                }));
            }));
        } else {
            // a settle with no pass only says that the owner took the messages: no wait for its output
            saman::delivered(reply.send(mine), "a test's settle");
        }
    }
    // the disk register's decided rows go to the file on the store's one connection, as the batch ends
    Queue::write_disk_rows(core);
    // the restore is answered when what it decided is on the disk, and after what it gave the job layer (the same file
    // thread, in order): the job layer then runs its restart story over it
    for (r, adopted) in restores {
        core.gate.push(Box::new(move |_, q, _| {
            q.files.run(Box::new(move |_b| {
                saman::delivered(r.send(adopted), "restore reply");
            }));
        }));
    }
    core.end_turn(b, q);
    if stop {
        // the owner ends: what the writer has is acknowledged and carried out, and what it has not is dropped. A writer
        // stuck past the bound takes the forced end, and the owner does not end before it: the hub's stop (which joins
        // the owner before it lets the hub's lock go) never lets a next hub open `jobs.db` beside this writer
        let state = core.store.close(b, jb::CLOSE_BOUND);
        core.end_turn(b, q);
        core.gate.drop_all();
        if matches!(state, urdr::StoreState::Stuck { .. }) {
            q.writer_stuck(core, &state);
        }
    }
    q.writer_look(core);
    // what the clock waits for, and whether a job here needs its use read: told to the tasks that wait on it
    q.publish_clock(core, now);
    let took = began.elapsed();
    report.batch_took(u64::try_from(took.as_millis()).unwrap_or(u64::MAX));
    let took = began_real.elapsed();
    if took > Duration::from_millis(100) {
        tracing::warn!(
            "runners: the queue's owner thread took {took:?} for a batch; most of it: {}",
            kinds::slowest(&spent).unwrap_or_default()
        );
    }
    !stop
}

/// The kind a message is timed under ([`kinds`]): a runner's frame by its `t` word, any other by what it is.
fn kind_of(m: &Msg) -> String {
    match m {
        Msg::Tick => "tick".into(),
        Msg::Due => "due".into(),
        Msg::Sample => "sample".into(),
        Msg::Link(ev) => match &**ev {
            LinkEvent::Frame { frame, .. } => match frame {
                Frame::Key(_) => "key".into(),
                Frame::Log { .. } => "log".into(),
                other => other
                    .loggable()
                    .and_then(|text| kinds::tag_of(&text))
                    .unwrap_or_else(|| "frame".into()),
            },
            LinkEvent::Logged { .. } => "logged".into(),
            LinkEvent::LogGap { .. } => "log-gap".into(),
            LinkEvent::Clock { .. } => "clock".into(),
            LinkEvent::Lost { .. } => "lost".into(),
            LinkEvent::Bye { .. } => "bye".into(),
        },
        Msg::Submit { .. } => "submit".into(),
        Msg::Ask(_) => "ask".into(),
        Msg::Setup(_) => "setup".into(),
        #[cfg(any(test, feature = "test-support"))]
        Msg::Settle(..) => "settle".into(),
        Msg::FileDone { what, .. } => format!("file: {what}"),
        Msg::Told(_) => "told".into(),
        Msg::Restore { .. } => "restore".into(),
        Msg::Acked => "acked".into(),
        Msg::Stop => "stop".into(),
    }
}

/// A message of KIND took TOOK: the queue's table (the stall dump) and this batch's (the slow batch's warning) hold it.
fn spend(
    q: &Queue,
    spent: &mut std::collections::BTreeMap<String, kinds::Spent>,
    kind: String,
    took: Duration,
) {
    q.kinds.end(&kind, took);
    let e = spent.entry(kind).or_default();
    e.count += 1;
    e.total += took;
    e.longest = e.longest.max(took);
}

/// The name the stall report and its notice give the writer.
pub const WRITER_NAME: &str = "jobs.db's writer";
/// The key of the stall's notice: one condition, cleared when the writer catches up.
pub const WRITER_NOTICE: &str = "jobs-writer-stall";

impl Queue {
    /// At the end of each batch: the owner's report names how far the writer is behind, and a stall (no ack for
    /// [`jb::WRITER_ACK_BOUND`] while a batch waits) is reported once per episode, with a notice to the user.
    pub(super) fn writer_look(&self, core: &mut Core) {
        let behind = core.store.behind();
        self.mail
            .report()
            .behind(behind.depth, core.store.oldest_sent_ms());
        match (behind.stalled(), core.writer_stalled) {
            (true, false) => {
                core.writer_stalled = true;
                let text = format!(
                    "{WRITER_NAME} stalls: {} batches wait, the oldest for {} ms",
                    behind.depth, behind.age_ms
                );
                tracing::warn!("runners: {text}");
                self.keys.tell_event(
                    "notice",
                    serde_json::json!({"source": "hub", "level": "warning", "key": WRITER_NOTICE,
                                       "life": "condition", "text": text}),
                );
            }
            (false, true) => {
                core.writer_stalled = false;
                let text = format!("{WRITER_NAME} caught up");
                tracing::info!("runners: {text}");
                self.keys.tell_event(
                    "notice",
                    serde_json::json!({"source": "hub", "level": "info", "key": WRITER_NOTICE,
                                       "life": "condition", "text": text, "clear": true}),
                );
            }
            _ => {}
        }
    }

    /// What each batch gives the job layer: taken once, by the task that carries it out.
    pub fn take_out(&self) -> Option<mpsc::UnboundedReceiver<Out>> {
        saman::lock(&self.out_rx).take()
    }

    /// The owner caught a panic with payload P: its text, kept for the asker whose ask ended with no answer.
    fn note_panic(&self, p: &(dyn std::any::Any + Send)) -> String {
        let text = p
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no text".into());
        *saman::lock(&self.panicked) = Some(text.clone());
        text
    }

    /// Why an ask got no answer: the text of the owner's last panic, if it had one (an ask that was in a batch that
    /// panicked ends with no answer at once), else none. Only the test door (`hand`) calls it.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn owner_ended(&self) -> Option<String> {
        saman::lock(&self.panicked).clone()
    }

    /// The owner thread is about to end by itself, WHY (the first reason stays): the one writer of [`Queue::down`].
    fn goes_down(&self, why: String) {
        tracing::error!("runners: down: {why}");
        // a second reason comes from the end that the first one began
        self.down.get_or_init(|| why);
        self.went_down.send_replace(true);
    }

    /// Turns true when the queue goes down.
    pub fn down_watch(&self) -> tokio::sync::watch::Receiver<bool> {
        self.went_down.subscribe()
    }

    /// Why the queue takes nothing more: its owner thread ended by itself. None while it runs, and after a stop.
    pub fn down(&self) -> Option<&str> {
        self.down.get().map(String::as_str)
    }

    /// The answer R of an ask; an error of a queue that is down says why, not only that the ask was cancelled.
    fn or_down<R>(&self, r: villa::Result<R>) -> villa::Result<R> {
        r.map_err(|e| match self.down() {
            Some(why) => villa::Error::new(e.kind(), format!("the runners are down: {why}")),
            None => e,
        })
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
        Ok(match self.submit_once(s, None).await? {
            Ok(Submitted::New(slot)) => Ok(slot),
            Ok(Submitted::Before(id)) => Err(format!("job {id} answered a job with no request")),
            Err(why) => Err(why),
        })
    }

    /// [`Queue::submit_owned`] of a REQUEST that may come again: the job that it made before is the answer then.
    pub async fn submit_once(
        self: &Arc<Self>,
        s: Submit,
        request: Option<Request>,
    ) -> villa::Result<Result<Submitted, String>> {
        let answer = acked_within(
            &self.kinds,
            self.local.store_bounds().ask_bound(),
            self.mail.ask(|reply| Msg::Submit {
                s: Box::new(s),
                request,
                reply,
            }),
        )
        .await;
        self.or_down(answer)
    }

    /// The job that REQUEST made before, when it did ([`Store::made_by`]).
    pub async fn made(&self, request: &Request) -> villa::Result<Option<String>> {
        let request = request.clone();
        self.ask_owner(move |_, _, st| st.store.made_by(&request))
            .await?
            .transpose()
    }

    /// The restart story: KEPT put back, and the store's restart with the kernel's word on each job's process here. Until
    /// it has run the owner holds every other message. The jobs here that go on: those whose processes it adopted, and
    /// those whose process is gone and left its own exit (LEFT), which the caller ends.
    pub async fn restore(
        &self,
        kept: Kept,
        left: super::core::LeftBy,
    ) -> villa::Result<HashSet<String>> {
        self.mail
            .ask(|reply| Msg::Restore {
                kept: Box::new(kept),
                alive: Alive::Kernel(left),
                reply,
            })
            .await
    }

    /// [`Queue::restore`] for a test's queue, whose jobs have no real process: the jobs in ALIVE live, the others are gone.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn restore_owned(&self, kept: Kept, alive: HashSet<String>) -> villa::Result<()> {
        self.mail
            .ask(|reply| Msg::Restore {
                kept: Box::new(kept),
                alive: Alive::Ids(alive),
                reply,
            })
            .await
            .map(|_adopted| ())
    }

    /// F run on the owner thread over the state, with its answer. F may use the queue's methods, never `ask` (an error
    /// there). The queue's public methods are the closed set of callers; the tests of this module are the others.
    pub(super) async fn ask_owner<R: Send + 'static>(
        &self,
        f: impl FnOnce(&saman::Blocking, &Queue, &mut Core) -> R + Send + 'static,
    ) -> villa::Result<R> {
        let answer = acked_within(
            &self.kinds,
            self.local.store_bounds().ask_bound(),
            self.mail.ask(|reply| {
                Msg::Ask(Box::new(
                    move |b: &saman::Blocking, q: &Queue, st: &mut Core| {
                        let touched = st.store.touched();
                        let answer = f(b, q, st);
                        st.answer(reply, answer, touched, "owner ask reply");
                    },
                ))
            }),
        )
        .await;
        self.or_down(answer)
    }

    /// F run on the owner thread over the state, with no answer and no permit: a message made where nothing can wait (in
    /// a `Drop`). It waits for the restore, as every message but a setup does.
    pub(super) fn tell_owner(
        &self,
        f: impl FnOnce(&saman::Blocking, &Queue, &mut Core) + Send + 'static,
    ) {
        self.mail.tell(Msg::Ask(Box::new(f)));
    }

    /// [`Queue::ask_owner`] for what runs before the restore has run (the hub's start, and the restore's own reads): it
    /// is answered at once, however long the restore takes to come.
    pub(super) async fn setup_ask<R: Send + 'static>(
        &self,
        f: impl FnOnce(&saman::Blocking, &Queue, &mut Core) -> R + Send + 'static,
    ) -> villa::Result<R> {
        acked_within(
            &self.kinds,
            self.local.store_bounds().ask_bound(),
            self.mail.ask(|reply| Self::setup_msg(f, reply)),
        )
        .await
    }

    /// [`Queue::setup_ask`] from a thread with no runtime, which blocks: the answer, or `StoreTooSlow` once
    /// the ask bound (`jobs.sizing.store.ask-bound-s`) has passed on the clock this thread reads (the same bound and error as an async ask's, with
    /// no tokio timer). Only the test door (`hand`) calls it.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn setup_ask_blocking<R: Send + 'static>(
        &self,
        f: impl FnOnce(&saman::Blocking, &Queue, &mut Core) -> R + Send + 'static,
    ) -> villa::Result<R> {
        self.mail
            .ask_within(
                |reply| Self::setup_msg(f, reply),
                self.local.store_bounds().ask_bound(),
            )
            .map_err(|e| {
                if e.kind() == villa::Kind::Timeout {
                    store_too_slow()
                } else {
                    e
                }
            })
    }

    /// The setup message that runs F and sends its answer to REPLY, after the ack of what F wrote.
    fn setup_msg<R: Send + 'static>(
        f: impl FnOnce(&saman::Blocking, &Queue, &mut Core) -> R + Send + 'static,
        reply: tokio::sync::oneshot::Sender<R>,
    ) -> Msg {
        Msg::Setup(Box::new(
            move |b: &saman::Blocking, q: &Queue, st: &mut Core| {
                let touched = st.store.touched();
                let answer = f(b, q, st);
                st.answer(reply, answer, touched, "owner setup reply");
            },
        ))
    }

    /// F run on the owner thread at once, even before the restore, with no answer and no permit: a registration the
    /// hub's start makes where nothing can wait.
    pub(super) fn setup_tell(
        &self,
        f: impl FnOnce(&saman::Blocking, &Queue, &mut Core) + Send + 'static,
    ) {
        self.mail.tell(Msg::Setup(Box::new(f)));
    }

    /// The job layer carried out the ends of CHECKS: the store acknowledges them.
    pub fn told(&self, checks: Vec<String>) {
        self.mail.tell(Msg::Told(checks));
    }

    /// What the owner thread does now and since when, how many messages wait and how long the first of the last batch
    /// waited, how long that batch took, and how many batches it took: read from atomics, so it answers while the owner is
    /// busy (`ratatoskr debug stacks`). Its times are on the hub's clock.
    pub fn owner_report(&self) -> saman::owner::ReportNow {
        self.mail.report().now()
    }

    /// What the owner thread has in hand now and for how long, and the kinds of message it spent most time on since the hub
    /// began (the stall dump's lines; read under a lock of its own, so it answers while the owner is busy).
    pub fn owner_kinds(&self) -> String {
        self.kinds.text(8)
    }

    /// The owner thread's report itself (atomics, and its beat): the hub's control thread reads it for `status`.
    pub fn owner_handle(&self) -> std::sync::Arc<saman::owner::OwnerReport> {
        self.mail.report().clone()
    }

    /// The state built again from the job store, after a panic left it half changed (the owner thread's own call): its
    /// jobs are the store's, so none ends. What is not job state carries over: the readers of settings, the ends that
    /// waited for a tick, the disk register's sources, the telemetry watchers, the store's bus, the runners' upgrade
    /// drains and links (each says `hello` again and is ready at its `hello-ok`, as at a new link). The slots made
    /// before it are of an older generation: their release is ignored. The copies of the registry's records (the
    /// pauses, this machine's opt-ins) carry over. The keyed logs' redactors go, as at a hub
    /// restart. The old connection ends before the fresh one opens (one writing connection). False when the store does
    /// not open again: its file is gone from the old state, and the owner ends.
    pub(super) fn rebuild(&self, b: &saman::Blocking, st: &mut Core) -> bool {
        #[cfg(test)]
        if self.fail_rebuild.swap(false, Ordering::SeqCst) {
            panic!("a test panic in the rebuild");
        }
        // what the panicking turn staged and made is dropped (its asks get `Cancelled`); the batches already sent stay
        st.gate.drop_unbound();
        // the old writer ends after it has committed every batch sent: `jobs.db` has one writing connection at every
        // moment, never the old and the fresh one side by side. What waited for those batches is carried out over the
        // old state, once, and what is left is dropped.
        let state = st.store.close(b, jb::CLOSE_BOUND);
        st.end_turn(b, self);
        st.gate.drop_all();
        // a writer stuck past the bound: no rebuild in this process. The forced end ends it, and the next start rebuilds
        // from the store
        if matches!(state, urdr::StoreState::Stuck { .. }) {
            self.writer_stuck(st, &state);
            return false;
        }
        // another file stands at the path, or none: it does not hold what the old writer wrote, so it is not opened
        if let (urdr::StoreState::Ended(urdr::state::End::FileChanged(_)), Some(why)) =
            (&state, st.store.failure())
        {
            self.goes_down(format!("the job store ended: {why}"));
            return false;
        }
        // the next writer opens with the end of the old one, on the same disks (the hub's): no path opens beside a writer
        // that has not ended
        let (Some(ended), Some(disks)) = (st.store.ended(), st.store.disks()) else {
            tracing::error!("runners: the old job store's writer has no end: no rebuild");
            return false;
        };
        let mut store = match jb::Store::open_writer_after(b, &self.store_file, &ended, &disks) {
            Ok(s) => s,
            Err(e) => {
                self.goes_down(format!(
                    "the job store does not open again: {}",
                    e.message()
                ));
                // the old state has no file now: the owner ends, and every ask is cancelled
                return false;
            }
        };
        store.on_ack(Self::ack_wake(&self.mail, &self.ack_pending));
        self.ack_pending.store(false, Ordering::SeqCst);
        *saman::lock(&self.views) = store.views();
        if let Some(bus) = saman::lock(&self.bus).clone() {
            store.publish_to(bus);
        }
        let mut fresh = Self::core_over(store);
        // the runners' sessions keep their gate: what they hold carries over
        fresh.gate = st.gate.clone();
        // one route table: every link's read loop holds the queue's `routes`, so the fresh state writes into that one
        fresh.routes = self.routes.clone();
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        fresh.sizing = st.sizing.take();
        fresh.wait_limit = st.wait_limit.take();
        fresh.retention = st.retention.take();
        // what no store holds carries over: the ends given outside a tick, the disk register's sources and the
        // telemetry watchers (the hub's start gave them, and the runners' links stay)
        fresh.outbox = std::mem::take(&mut st.outbox);
        fresh.disk.carry_sources(&mut st.disk);
        fresh.telemetry = std::mem::take(&mut st.telemetry);
        // the copies of the registry's records (the pauses, this machine's opt-ins): the registry writes them only at a
        // change, so the fresh state takes them, never an empty set (audit D5)
        fresh.paused = std::mem::take(&mut st.paused);
        fresh.local_enabled = std::mem::take(&mut st.local_enabled);
        for (name, mut r) in std::mem::take(&mut st.runners) {
            r.session.send(fresh.machine_frame(&name, r.r.role));
            r.session.send(Frame::Hello {
                version: PROTO_VERSION,
                hub_id: self.hub_id.clone(),
            });
            // another runner that has its account still has it: only the user's word dials it again
            let taken = r.link.account().map(String::from);
            r.link = LinkFacts::new_link();
            if let Some(who) = taken {
                r.link.account_taken(who);
            }
            r.next_check = 0;
            r.check = None;
            r.skew = None;
            r.heard_at = None;
            r.ready = None;
            r.version = Default::default();
            r.pull = None;
            r.waiting_told = None;
            r.head_told = None;
            r.prio_told.clear();
            r.busy_held.clear();
            r.slot_ended.clear();
            r.never_held.clear();
            fresh.runners.insert(name, r);
        }
        let old = std::mem::replace(st, fresh);
        saman::lock(&self.redact).clear();
        self.tick_pending.store(false, Ordering::SeqCst);
        // the old state goes after its lock: its store's open transaction, if the panic left one, ends here
        drop(old);
        true
    }

    /// What ends the process when the job store's writer is stuck past its close's bound: the hub's control thread ends
    /// it (set once, at the hub's start). Unset, the forced end exits the process with [`FORCED_EXIT`].
    pub fn set_forced_end(&self, f: ForcedEnd) {
        if self.forced_end.set(f).is_err() {
            tracing::warn!("runners: the queue's forced end was set before: the first stays");
        }
    }

    /// The job store's writer is STATE (`Stuck`): the stall record (the writer, its call, since when), then the forced
    /// end. When the forced end returns (a test's), the owner waits for the writer to end: it never ends before it, so
    /// the hub's lock goes only with the process, and the bound of this wait is the forced end.
    pub(super) fn writer_stuck(&self, st: &mut Core, state: &urdr::StoreState) {
        if let urdr::StoreState::Stuck { since_ms, call } = state {
            tracing::error!(
                writer = "jobs.db",
                call = %call,
                since_ms = since_ms,
                "runners: the job store's writer is stuck past its close's bound: the forced end"
            );
        }
        match self.forced_end.get() {
            Some(f) => f(state),
            None => std::process::exit(FORCED_EXIT),
        }
        st.store.join_writer();
    }

    /// How many rebuilds a minute the owner makes before it stops.
    fn rebuild_cap(&self) -> usize {
        #[cfg(test)]
        return self.rebuild_cap.load(Ordering::SeqCst);
        #[cfg(not(test))]
        REBUILDS_PER_MINUTE
    }

    /// The owner thread is asked to end, and this does not wait for it: what waits in the mailbox after the stop gets
    /// `Cancelled`.
    pub fn stop_soon(&self) {
        self.mail.tell(Msg::Stop);
    }

    /// The queue's stop, the one way it ends (it blocks: off the runtime). The owner thread ends after the message it takes
    /// now and is joined, which ends the job store's writer and frees `jobs.db`'s lease; the file thread is joined after
    /// it (it carries out what the owner decided last); the task of this machine's runner process ends, and its
    /// session with the queue's state. Then [`Queue::is_stopped`] is true. What the writer's join gave is the file's end
    /// ([`jb::Ended`], what [`Queue::open_after`] takes); none when the writer did not end (stuck: the forced end took
    /// the process), or the owner ended in a panic, or the queue was stopped before.
    pub(super) fn end_inner(&self, b: &saman::Blocking) -> Option<jb::Ended> {
        self.stopped.store(true, Ordering::SeqCst);
        // the runner process's task first: it holds a handle of the queue and ends its supervisor's loop
        if let Some(task) = saman::lock(&self.runner).take() {
            task.abort();
        }
        self.stop_soon();
        let thread = saman::lock(&self.owner).take()?;
        let ended = match saman::join(b, thread) {
            Ok(ended) => ended,
            Err(_) => {
                tracing::error!("runners: the queue's owner thread ended in a panic");
                None
            }
        };
        if !self.files.stop(b) {
            tracing::error!("runners: the queue's file thread ended in a panic");
        }
        if !self.disk.stop(b) {
            tracing::error!("runners: the queue's disk thread ended in a panic");
        }
        ended
    }

    /// The owner handle dropped without [`QueueOwner::end`]: the stop is asked for and nothing is waited for (a `Drop`
    /// never blocks): the runner process's task is aborted and the owner told to stop.
    pub(super) fn abandon(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(task) = saman::lock(&self.runner).take() {
            task.abort();
        }
        self.stop_soon();
    }

    /// Whether [`Queue::stop`] has run: what holds the queue weakly (the runner process's supervisor) ends then.
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// TASK keeps this machine's runner process; the queue's stop ends it ([`Queue::end`]).
    pub(crate) fn keep_runner(&self, task: eykt::clock::Spawned<()>) {
        *saman::lock(&self.runner) = Some(task);
    }

    /// The task of this machine's runner process ended and awaited: its future is dropped, and with it the process's
    /// pipes and the process (a drop of the child kills its group). The hub's stop does this before [`Queue::end`], which
    /// only asks for it when it finds the task still there (the queue's tests). A task ended before: nothing to do.
    pub async fn stop_runner(&self) {
        let task = saman::lock(&self.runner).take();
        if let Some(task) = task {
            // the abort is the end asked for
            let r = task.stop().await;
            if r.as_ref()
                .is_err_and(|e| e.kind() != villa::Kind::Cancelled)
            {
                annall::done(r, "the local runner");
            }
        }
    }

    /// A message that panics on the owner thread: the tests of the rebuild (and of the job layer's restart story after
    /// it) start one with it. The asker gets an error.
    #[cfg(test)]
    pub(crate) async fn owner_panics(&self) -> villa::Result<()> {
        self.ask_owner(|_, _, _| panic!("a test panic in a message of the owner thread"))
            .await
    }

    /// Up to N rebuilds a minute (a property test panics more often than the limit allows).
    #[cfg(test)]
    pub(super) fn rebuilds_up_to(&self, n: usize) {
        self.rebuild_cap.store(n, Ordering::SeqCst);
    }

    /// The owner panics right after the next submit entered the store, before it answered: the asker gets `Cancelled`
    /// for a job the store holds.
    #[cfg(test)]
    pub(crate) fn panics_after_next_submit(&self) {
        self.panic_after_submit.store(true, Ordering::SeqCst);
    }

    /// The next rebuild panics (the tests of the rebuild's own failure).
    #[cfg(test)]
    pub(super) fn rebuild_panics_once(&self) {
        self.fail_rebuild.store(true, Ordering::SeqCst);
    }

    /// Which state the slots belong to now: it grows with each rebuild.
    #[cfg(test)]
    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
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

impl Msg {
    /// Whether the owner takes this message before its restore has run: a setup and the writer's ack always; in a hand-fed
    /// queue (STEP) also what a test feeds by hand: its settle, tick, due, sample and link events (some tests never restore
    /// such a queue).
    fn before_restore(&self, step: bool) -> bool {
        matches!(self, Msg::Setup(_) | Msg::Acked) || self.fed_by_hand(step)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn fed_by_hand(&self, step: bool) -> bool {
        matches!(self, Msg::Settle(..))
            || (step && matches!(self, Msg::Tick | Msg::Due | Msg::Sample | Msg::Link(_)))
    }

    #[cfg(not(any(test, feature = "test-support")))]
    fn fed_by_hand(&self, _step: bool) -> bool {
        false
    }
}

impl Queue {
    /// The time of day the owner stamps its batch with: the clock's, and in a hand-fed test the one its helpers name
    /// ([`Queue::sync_clock`]).
    pub(super) fn now_secs(&self) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        {
            let t = self.test_now.load(Ordering::SeqCst);
            if t != 0 {
                return t;
            }
        }
        crate::clock::wall_secs() as u64
    }
}

impl Queue {
    /// Whether this queue is hand-fed (a test's): its owner passes for the messages that drive it only.
    #[cfg(any(test, feature = "test-support"))]
    fn stepping(&self) -> bool {
        self.step.load(Ordering::SeqCst)
    }

    /// Whether this queue is hand-fed: never, outside a test.
    #[cfg(not(any(test, feature = "test-support")))]
    fn stepping(&self) -> bool {
        false
    }
}
