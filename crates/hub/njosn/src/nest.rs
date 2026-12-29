//! The nesting state (docs/develop/njosn.md, "Nesting"): one pure state machine for every subscription of an outer
//! listener, and for which task is in which one. [`Tree::apply`] is the one writer. It does no I/O: the answering thread
//! reads `/proc` and the kernel before it and answers after it, and the result of an answer comes back as an input
//! ([`Input::AddfdDone`]). Each decision is made and committed in one call, before any answer is sent.
//!
//! - **One owner.** A subscription's state is its [`SubState`] here and nowhere else. A task's membership is a field of
//!   its record, written at its first sight from its parent's record, by key tid and start time (a reused tid is another
//!   task). No second set of members exists.
//! - **A stream ends only when the tree says so.** `live` counts the members that are not gone (a child that a parent
//!   was seen to make counts from the moment it is learned, before its first call). `inflight` counts the calls of
//!   members that are answered and not yet emitted. The end is an output of whichever input brings both to zero.
//! - **A pending install is ended by the result of its answer only.** A notification of the installer while its install
//!   is pending (a restart after a signal, or an answer that went out and woke the task first) decides nothing; its
//!   call is counted in the subscription, so a woken task's next call holds the stream's end. The
//!   listener holds the next install back until the result is applied (its install gate), so the next decision never
//!   sees a membership that is about to be dropped.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use crate::event::TaskId;

/// A subscription's number, in the order its installs were decided.
pub(crate) type SubId = u64;

/// What the answer to an install did, as the answering thread saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AddFd {
    /// The task has the fd as the call's result.
    Ok,
    /// The task went (`ENOENT`, `ESRCH`): nothing was installed and nobody waits for an answer.
    Gone,
    /// The kernel refused (`EBADF`, `EMFILE`, ...): the task waits for another answer.
    Failed(i32),
}

/// A subscription's life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubState {
    /// Decided, and the install is not answered yet.
    Pending { tid: u32, notif: u64 },
    /// The task has the fd.
    Installed,
    /// The end frame is queued; the pump writes it.
    Ending { complete: bool },
    /// The pump ended.
    Ended,
}

/// What the answering threads and the table tell the tree.
#[derive(Clone, Debug)]
pub(crate) enum Input {
    /// A notification of `task`: the call is counted in flight in its subscription.
    /// `forks`: the call makes a task (a fork or a clone). It is decided before the answer, because the new task may
    /// make its first call as soon as the answer is sent: the new task is covered by what covers `task` now.
    Notified { task: TaskId, forks: bool },
    /// The call of `task` that was notified with `forks` went away before its answer (a signal, an exit): it made no task.
    ForkAborted { task: TaskId },
    /// `task`'s install call is one that the outer serves: decide it.
    Install { task: TaskId, notif: u64 },
    /// The answer to an install, as the kernel took it.
    AddfdDone {
        task: TaskId,
        notif: u64,
        sub: SubId,
        result: AddFd,
    },
    /// A call that was counted has had its events emitted.
    Emitted { sub: SubId },
    /// First sight of `task`, whose parent is `parent`.
    Born {
        task: TaskId,
        parent: Option<TaskId>,
    },
    /// A parent was seen to have a child `child` that was not seen yet (it has had no notified call).
    Learned { child: u32, parent: TaskId },
    /// `task` is gone (an exit, a reused tid, a child found ended, the end of the listener).
    Gone { task: TaskId },
    /// The pump of `sub` read the inner supervisor's `Hello`. It decides nothing: the pump reads the `Hello` when its
    /// thread runs, so the tree may learn it after the stream's end, and no end waits for it or is decided by it.
    Hello { sub: SubId },
    /// The pump thread of `sub` ended (it tells this itself, whatever ended it).
    PumpEnded { sub: SubId },
    /// The kernel says that no task is left: every open stream ends as complete as the tree knows.
    Hup,
    /// The listener was stopped: every open stream ends incomplete.
    Stop,
}

/// What the answering thread does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// The answer to every [`Input::Notified`]: every event of the call goes to stream `to` (none: to no stream), also
    /// when the task is gone before the events go out; this is never asked again later. `counted`: the call is counted
    /// in flight in `to`, so send [`Input::Emitted`] when its events are out.
    Call { to: Option<SubId>, counted: bool },
    /// The install is decided: make the stream and answer with its fd.
    Serve(SubId),
    /// The task is in a subscription: the kernel refuses (`EBUSY`).
    Busy,
    /// The stream ends: its end frame goes out.
    EndStream { sub: SubId, complete: bool },
    /// The subscription is over before it had a stream that someone reads: let its pump go.
    Drop(SubId),
    /// The install could not be answered with a fd: answer with this errno, and count a refused listener.
    Refuse { errno: i32 },
}

struct Sub {
    state: SubState,
    live: u32,
    inflight: u32,
    /// A task may be a member that this subscription does not have (a new thread that could belong to this one or to
    /// another): its stream ends as incomplete (`End { complete: false }`, which the recorder reads as "key the whole
    /// tree"), never as complete.
    uncertain: bool,
    /// The inner supervisor said `Hello` (its pump read it).
    heard: bool,
}

struct Rec {
    task: TaskId,
    sub: Option<SubId>,
    /// Seen as a child of a task that was not seen itself: its `start` is not known.
    learned: bool,
    /// What covered this task at each of its calls that make a task, oldest first: its children take them in order.
    forks: VecDeque<Option<SubId>>,
}

/// The subscriptions and the members of one outer listener.
#[derive(Default)]
pub(crate) struct Tree {
    tasks: HashMap<u32, Rec>,
    subs: BTreeMap<SubId, Sub>,
    next: SubId,
}

impl Tree {
    /// The subscription whose stream gets `task`'s events: none for a task that is in none.
    pub(crate) fn route(&self, task: TaskId) -> Option<SubId> {
        let s = self.member_of(task)?;
        matches!(
            self.subs.get(&s)?.state,
            SubState::Pending { .. } | SubState::Installed
        )
        .then_some(s)
    }

    /// The subscription that `task` is a member of, open or not (a stream whose pump ended keeps its members: a second
    /// install of one is still refused, as by a real listener above the task).
    fn member_of(&self, task: TaskId) -> Option<SubId> {
        let r = self.tasks.get(&task.tid)?;
        // another task of this tid (a reused tid's old task) is not this record's
        if r.task != task && !r.learned {
            return None;
        }
        r.sub
    }

    /// The state of a subscription (none: it never was, or it ended and left).
    #[cfg(test)]
    pub(crate) fn state(&self, sub: SubId) -> Option<SubState> {
        self.subs.get(&sub).map(|s| s.state)
    }

    /// How many notes of calls that make a task `tid` has, which no child took.
    #[cfg(test)]
    pub(crate) fn fork_notes(&self, tid: u32) -> usize {
        self.tasks.get(&tid).map_or(0, |r| r.forks.len())
    }

    /// Whether any subscription is not over.
    #[cfg(test)]
    pub(crate) fn open(&self) -> bool {
        self.subs
            .values()
            .any(|s| !matches!(s.state, SubState::Ended))
    }

    /// The one writer: decide and commit `input`, and say what to do.
    pub(crate) fn apply(&mut self, input: Input) -> Vec<Output> {
        // the state history of the whole nesting: one line per input, with what it decided and every subscription after
        let shown = tracing::enabled!(tracing::Level::TRACE).then(|| format!("{input:?}"));
        let out = self.step(input);
        if let Some(input) = shown {
            tracing::trace!(%input, ?out, subs = %self.summary(), "nest apply");
        }
        out
    }

    /// Every subscription's state and counts, for the trace.
    fn summary(&self) -> String {
        self.subs
            .iter()
            .map(|(id, s)| {
                format!(
                    "{id}:{:?} live={} inflight={} heard={}",
                    s.state, s.live, s.inflight, s.heard
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn step(&mut self, input: Input) -> Vec<Output> {
        let mut out = Vec::new();
        match input {
            Input::Notified { task, forks } => self.notified(task, forks, &mut out),
            Input::ForkAborted { task } => {
                // the task has one call at a time: its newest note is this call's
                if let Some(r) = self.tasks.get_mut(&task.tid).filter(|r| r.task == task) {
                    r.forks.pop_back();
                }
            }
            Input::Install { task, notif } => self.install(task, notif, &mut out),
            Input::AddfdDone {
                task,
                notif,
                sub,
                result,
            } => self.addfd_done(task, notif, sub, result, &mut out),
            Input::Emitted { sub } => {
                if let Some(s) = self.subs.get_mut(&sub) {
                    s.inflight = s.inflight.saturating_sub(1);
                }
                self.try_end(sub, &mut out);
            }
            Input::Born { task, parent } => self.born(task, parent, &mut out),
            Input::Learned { child, parent } => self.learned(child, parent),
            Input::Gone { task } => self.gone(task, &mut out),
            Input::Hello { sub } => {
                if let Some(s) = self.subs.get_mut(&sub) {
                    s.heard = true;
                }
            }
            Input::PumpEnded { sub } => {
                if let Some(s) = self.subs.get_mut(&sub) {
                    s.state = SubState::Ended;
                }
            }
            Input::Hup => self.end_all(true, &mut out),
            Input::Stop => self.end_all(false, &mut out),
        }
        out
    }

    fn notified(&mut self, task: TaskId, forks: bool, out: &mut Vec<Output>) {
        // A notification of the installer while its install is pending (the call restarted after a signal, or the answer
        // went out and its result is not applied yet) decides nothing: the result of the answer is the one input that
        // ends a pending install, and the next install waits for it (the listener's install gate).
        let covering = self.route(task);
        if forks && let Some(r) = self.tasks.get_mut(&task.tid) {
            r.forks.push_back(covering);
        }
        // a call of a subscription is counted, also while it is pending: the `ADDFD` with `SEND` answers the install and
        // wakes the task before its result is applied here, so the task's next call (and its exit) may come first, and
        // its events must hold the stream's end (r06). A restarted install's call counted in a subscription that never
        // takes is no harm: `drop_pending` removes the subscription with its count.
        let mut counted = false;
        if let Some(sub) = covering
            && let Some(s) = self.subs.get_mut(&sub)
            && matches!(s.state, SubState::Installed | SubState::Pending { .. })
        {
            s.inflight += 1;
            counted = true;
        }
        out.push(Output::Call {
            to: covering,
            counted,
        });
    }

    fn install(&mut self, task: TaskId, notif: u64, out: &mut Vec<Output>) {
        if self.member_of(task).is_some() {
            out.push(Output::Busy);
            return;
        }
        let id = self.next;
        self.next += 1;
        self.subs.insert(
            id,
            Sub {
                state: SubState::Pending {
                    tid: task.tid,
                    notif,
                },
                live: 0,
                inflight: 0,
                uncertain: false,
                heard: false,
            },
        );
        self.set_member(task, Some(id), false);
        // The task was in no subscription, so what its earlier forks noted is "covered by none". The children that are
        // alive were learned before this input (the caller reads them first); the entries of children that died unseen
        // would shift the order for the children made from now on.
        if let Some(r) = self.tasks.get_mut(&task.tid) {
            r.forks.clear();
        }
        out.push(Output::Serve(id));
    }

    fn addfd_done(
        &mut self,
        task: TaskId,
        notif: u64,
        sub: SubId,
        result: AddFd,
        out: &mut Vec<Output>,
    ) {
        // not this install's pending any more (a new notification of the tid dropped it): nothing to do
        let pending = matches!(
            self.subs.get(&sub).map(|s| s.state),
            Some(SubState::Pending { tid, notif: n }) if tid == task.tid && n == notif
        );
        if !pending {
            return;
        }
        match result {
            AddFd::Ok => {
                if let Some(s) = self.subs.get_mut(&sub) {
                    s.state = SubState::Installed;
                }
                // the installing task may have gone while the install was pending
                self.try_end(sub, out);
            }
            AddFd::Gone => self.drop_pending(sub, out),
            AddFd::Failed(errno) => {
                self.drop_pending(sub, out);
                out.push(Output::Refuse { errno });
            }
        }
    }

    /// A pending subscription is over without a stream: its member leaves, and it leaves.
    fn drop_pending(&mut self, sub: SubId, out: &mut Vec<Output>) {
        let Some(s) = self.subs.remove(&sub) else {
            return;
        };
        debug_assert!(matches!(s.state, SubState::Pending { .. }));
        for r in self.tasks.values_mut() {
            if r.sub == Some(sub) {
                r.sub = None;
            }
        }
        out.push(Output::Drop(sub));
    }

    /// Makes `task` a member of `sub` (or of none): its old subscription loses a live member, the new one gains one.
    fn set_member(&mut self, task: TaskId, sub: Option<SubId>, learned: bool) {
        let mut forks = VecDeque::new();
        if let Some(old) = self.tasks.remove(&task.tid) {
            if old.task == task {
                forks = old.forks;
            }
            if let Some(os) = old.sub
                && let Some(s) = self.subs.get_mut(&os)
            {
                s.live = s.live.saturating_sub(1);
            }
        }
        if let Some(s) = sub.and_then(|s| self.subs.get_mut(&s)) {
            s.live += 1;
        }
        self.tasks.insert(
            task.tid,
            Rec {
                task,
                sub,
                learned,
                forks,
            },
        );
    }

    /// The subscription that a task made by `parent` is born into: what covered the parent at the call that made it
    /// (the oldest one not taken), else what covers the parent now.
    fn inherited(&mut self, parent: Option<TaskId>) -> Option<SubId> {
        let r = self.tasks.get_mut(&parent?.tid)?;
        let s = match r.forks.pop_front() {
            Some(at_the_fork) => at_the_fork,
            None => r.sub,
        }?;
        matches!(
            self.subs.get(&s)?.state,
            SubState::Pending { .. } | SubState::Installed
        )
        .then_some(s)
    }

    /// `s` when it is a subscription that is not over.
    fn open_sub(&self, s: Option<SubId>) -> Option<SubId> {
        let s = s?;
        matches!(
            self.subs.get(&s)?.state,
            SubState::Pending { .. } | SubState::Installed
        )
        .then_some(s)
    }

    /// The subscription that a new thread of a known process is born into. A thread is made by another thread of its
    /// process, and which one is not told: each thread that made a task has a note of what covered it then. The
    /// new thread takes one note from each such thread: with one candidate that is certain. With several, nobody can
    /// tell whose the thread is. If the candidates are in one subscription (or none), the thread is a member of that
    /// one (too wide only widens a stream: a miss in the cache). If they are in several, the thread can be in only one
    /// (the lowest number), and every one of them is marked uncertain: its stream ends as incomplete, which the recorder
    /// reads as "key the whole tree" (a stream that lacks a task's calls could be a false green). With no candidate (its
    /// creator was never seen) the candidates are the threads of its process that are in a subscription.
    fn thread_sub(&mut self, task: TaskId) -> Option<SubId> {
        let mut fronts: Vec<(u32, Option<SubId>)> = self
            .tasks
            .values()
            .filter(|r| r.task.tgid == task.tgid && r.task.tid != task.tid)
            .filter_map(|r| r.forks.front().map(|f| (r.task.tid, *f)))
            .collect();
        let candidates: BTreeSet<SubId> = if fronts.is_empty() {
            self.tasks
                .values()
                .filter(|r| r.task.tgid == task.tgid && r.task.tid != task.tid)
                .filter_map(|r| self.open_sub(r.sub))
                .collect()
        } else {
            fronts.sort_unstable_by_key(|(tid, _)| *tid);
            for (tid, _) in &fronts {
                if let Some(r) = self.tasks.get_mut(tid) {
                    r.forks.pop_front();
                }
            }
            fronts
                .iter()
                .filter_map(|(_, s)| self.open_sub(*s))
                .collect()
        };
        if candidates.len() > 1 {
            // the thread is in one of them at most: each of them may lack its calls
            for s in &candidates {
                if let Some(x) = self.subs.get_mut(s) {
                    x.uncertain = true;
                }
            }
        }
        candidates.first().copied()
    }

    fn born(&mut self, task: TaskId, parent: Option<TaskId>, out: &mut Vec<Output>) {
        // a record under this tid: the child learned before its first call, or a reused tid's old task
        let mut sub = None;
        let mut old_sub = None;
        let mut known = false;
        if let Some(r) = self.tasks.get(&task.tid) {
            old_sub = r.sub;
            if r.learned {
                // decided when the parent was seen to have it, even when that was "in none"
                sub = r.sub;
                known = true;
            }
        }
        if !known {
            sub = if task.tid == task.tgid {
                self.inherited(parent)
            } else {
                self.thread_sub(task)
            };
        }
        self.set_member(task, sub, false);
        // a reused tid's old task was a member that is gone now
        if let Some(o) = old_sub
            && sub != Some(o)
        {
            self.try_end(o, out);
        }
    }

    fn learned(&mut self, child: u32, parent: TaskId) {
        if self.tasks.contains_key(&child) {
            return;
        }
        // a child that nothing covers is recorded too: its first call must not take what covers its parent later
        let sub = self.inherited(Some(parent));
        let task = TaskId {
            tid: child,
            tgid: child,
            start: 0,
        };
        self.set_member(task, sub, true);
    }

    fn gone(&mut self, task: TaskId, out: &mut Vec<Output>) {
        let Some(r) = self.tasks.get(&task.tid) else {
            return;
        };
        // an event of another task of this tid (a reused tid) is no end of the record's task
        if !(r.task == task || r.learned && task.start == 0) {
            return;
        }
        let sub = r.sub;
        self.tasks.remove(&task.tid);
        if let Some(s) = sub {
            if let Some(x) = self.subs.get_mut(&s) {
                x.live = x.live.saturating_sub(1);
            }
            self.try_end(s, out);
        }
    }

    /// The stream of `sub` ends when it is installed, no member is live and no call of a member is in flight.
    fn try_end(&mut self, sub: SubId, out: &mut Vec<Output>) {
        let Some(s) = self.subs.get_mut(&sub) else {
            return;
        };
        if s.state == SubState::Installed && s.live == 0 && s.inflight == 0 {
            let complete = !s.uncertain;
            s.state = SubState::Ending { complete };
            out.push(Output::EndStream { sub, complete });
        }
    }

    /// The listener ends: a pending install is dropped; each open stream ends, complete only when the kernel says that no
    /// task is left.
    fn end_all(&mut self, complete: bool, out: &mut Vec<Output>) {
        let ids: Vec<SubId> = self.subs.keys().copied().collect();
        for id in ids {
            match self.subs[&id].state {
                SubState::Pending { .. } => self.drop_pending(id, out),
                SubState::Installed => {
                    let mut complete = complete;
                    if let Some(s) = self.subs.get_mut(&id) {
                        complete &= !s.uncertain;
                        s.state = SubState::Ending { complete };
                    }
                    out.push(Output::EndStream { sub: id, complete });
                }
                SubState::Ending { .. } | SubState::Ended => {}
            }
        }
    }
}

#[cfg(test)]
mod tests;
