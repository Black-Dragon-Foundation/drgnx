//! The tree over its inputs, with no kernel and no thread: the named races of the nest review
//! (docs/specs/drgnx/2026-12-18-njosn-nest-review.md, N1 to N9) as scenarios, and a model-based property test over
//! random legal orders of a simulated kernel and three answering threads.
//! test-pattern: [D] pure; the property test is `proptest`, its model written apart from the tree.

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use super::*;

fn t(tid: u32) -> TaskId {
    TaskId {
        tid,
        tgid: tid,
        start: 1000 + u64::from(tid),
    }
}

/// A thread of process `tgid`.
fn thread(tid: u32, tgid: u32) -> TaskId {
    TaskId {
        tid,
        tgid,
        start: 1000 + u64::from(tid),
    }
}

fn born(tr: &mut Tree, task: TaskId, parent: Option<TaskId>) {
    assert!(tr.apply(Input::Born { task, parent }).is_empty());
}

fn notified(tr: &mut Tree, task: TaskId, _notif: u64) -> Vec<Output> {
    tr.apply(Input::Notified { task, forks: false })
}

/// `task` installs at `notif` and the kernel takes the fd: the subscription.
fn installed(tr: &mut Tree, task: TaskId, notif: u64) -> SubId {
    notified(tr, task, notif);
    let sub = match tr.apply(Input::Install { task, notif }).as_slice() {
        [Output::Serve(s)] => *s,
        other => panic!("the install is not served: {other:?}"),
    };
    let out = tr.apply(Input::AddfdDone {
        task,
        notif,
        sub,
        result: AddFd::Ok,
    });
    assert!(out.is_empty(), "{out:?}");
    sub
}

// [D] pure (N1): a failed `ADDFD` ends that one install: its pump goes, the task gets an error answer, and no stream
// ends; nothing in the tree says that the listener stops
#[test]
fn a_failed_addfd_drops_that_subscription_only() {
    let mut tr = Tree::default();
    let p = t(10);
    born(&mut tr, p, None);
    notified(&mut tr, p, 1);
    assert_eq!(
        tr.apply(Input::Install { task: p, notif: 1 }),
        [Output::Serve(0)]
    );
    let out = tr.apply(Input::AddfdDone {
        task: p,
        notif: 1,
        sub: 0,
        result: AddFd::Failed(libc::EBADF),
    });
    assert_eq!(
        out,
        [Output::Drop(0), Output::Refuse { errno: libc::EBADF }]
    );
    assert_eq!(tr.route(p), None, "the task is in no subscription");
    assert!(!tr.open(), "no subscription is left, and none ended");
}

// [D] pure (N1, the task went): `ENOENT` or `ESRCH` is no refusal: nobody waits for an answer
#[test]
fn an_addfd_of_a_task_that_went_drops_the_subscription_and_answers_nothing() {
    let mut tr = Tree::default();
    let p = t(10);
    born(&mut tr, p, None);
    notified(&mut tr, p, 1);
    tr.apply(Input::Install { task: p, notif: 1 });
    let out = tr.apply(Input::AddfdDone {
        task: p,
        notif: 1,
        sub: 0,
        result: AddFd::Gone,
    });
    assert_eq!(out, [Output::Drop(0)]);
}

// [D] pure (N2): two threads of one process install at the same time: each is its own root, so each gets its own
// subscription (the second decision sees the first one's pending), and a second install of one thread is refused
#[test]
fn two_threads_installing_at_once_each_get_one_subscription() {
    let mut tr = Tree::default();
    let (a, b) = (thread(10, 10), thread(11, 10));
    born(&mut tr, a, None);
    born(&mut tr, b, Some(a));
    notified(&mut tr, a, 1);
    notified(&mut tr, b, 2);
    assert_eq!(
        tr.apply(Input::Install { task: a, notif: 1 }),
        [Output::Serve(0)]
    );
    assert_eq!(
        tr.apply(Input::Install { task: b, notif: 2 }),
        [Output::Serve(1)]
    );
    assert_ne!(tr.route(a), tr.route(b));
    // the first install of `a` is answered; the same thread installs again: it is in a subscription, so it is refused
    tr.apply(Input::AddfdDone {
        task: a,
        notif: 1,
        sub: 0,
        result: AddFd::Ok,
    });
    notified(&mut tr, a, 3);
    assert_eq!(
        tr.apply(Input::Install { task: a, notif: 3 }),
        [Output::Busy]
    );
}

// [D] pure (N4/N9): a child that died before any call was made before the install, and nothing ever shows it: what its
// fork noted must not shift the children that the task makes after the install
#[test]
fn a_child_that_died_unseen_does_not_shift_the_children_made_after_the_install() {
    let mut tr = Tree::default();
    let p = t(10);
    born(&mut tr, p, None);
    // a fork whose child dies at once and is never seen
    tr.apply(Input::Notified {
        task: p,
        forks: true,
    });
    let sub = installed(&mut tr, p, 2);
    tr.apply(Input::Notified {
        task: p,
        forks: true,
    });
    let c = t(11);
    born(&mut tr, c, Some(p));
    assert_eq!(tr.route(c), Some(sub), "made after the install");
}

// [D] pure (N3): a signal removes the install and the call restarts as a new notification. The new notification decides
// nothing; the result of the first answer ends the pending install; and the restart's install (which the listener's
// install gate holds back until then) is decided afresh, not refused for a membership that never was
#[test]
fn a_restarted_install_is_decided_afresh() {
    let mut tr = Tree::default();
    let p = t(10);
    born(&mut tr, p, None);
    notified(&mut tr, p, 1);
    assert_eq!(
        tr.apply(Input::Install { task: p, notif: 1 }),
        [Output::Serve(0)]
    );
    // the kernel removed notification 1; the call came again as 2: nothing is decided by that (its events go to the
    // pending stream's queue, counted there; the drop below removes the count with the subscription)
    assert_eq!(
        notified(&mut tr, p, 2),
        [Output::Call {
            to: Some(0),
            counted: true
        }]
    );
    assert_eq!(tr.state(0), Some(SubState::Pending { tid: 10, notif: 1 }));
    // the first answer found its call removed
    let late = tr.apply(Input::AddfdDone {
        task: p,
        notif: 1,
        sub: 0,
        result: AddFd::Gone,
    });
    assert_eq!(late, [Output::Drop(0)]);
    assert_eq!(
        tr.apply(Input::Install { task: p, notif: 2 }),
        [Output::Serve(1)],
        "no wrong refusal"
    );
}

// [D] pure (N2, the answer wakes the task): the answer went out and its result is not applied yet; the task's next
// notification is in the same tree state as before, and the result then makes the subscription installed
#[test]
fn a_notification_between_an_answer_and_its_result_does_not_undo_the_install() {
    let mut tr = Tree::default();
    let p = t(10);
    born(&mut tr, p, None);
    notified(&mut tr, p, 1);
    let sub = match tr.apply(Input::Install { task: p, notif: 1 }).as_slice() {
        [Output::Serve(s)] => *s,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        notified(&mut tr, p, 2),
        [Output::Call {
            to: Some(sub),
            counted: true
        }],
        "the task went on; nothing is decided, and its call holds the stream's end"
    );
    let out = tr.apply(Input::AddfdDone {
        task: p,
        notif: 1,
        sub,
        result: AddFd::Ok,
    });
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(tr.state(sub), Some(SubState::Installed));
    assert_eq!(tr.route(p), Some(sub));
    notified(&mut tr, p, 3);
    assert_eq!(
        tr.apply(Input::Install { task: p, notif: 3 }),
        [Output::Busy]
    );
}

// [D] pure (N4): the last member exits before a child of it has made a call: the stream stays open for that child,
// and ends when the child is gone
#[test]
fn a_child_with_no_call_yet_keeps_the_stream_open_after_its_parent_exits() {
    let mut tr = Tree::default();
    let (p, c) = (t(10), t(11));
    born(&mut tr, p, None);
    let sub = installed(&mut tr, p, 1);
    // p forks c; c is blocked in a call that is not notified
    tr.apply(Input::Notified {
        task: p,
        forks: true,
    });
    tr.apply(Input::Emitted { sub });
    // p exits: its children are read, and p is gone
    notified(&mut tr, p, 3);
    tr.apply(Input::Learned {
        child: c.tid,
        parent: p,
    });
    assert!(tr.apply(Input::Gone { task: p }).is_empty());
    let end = tr.apply(Input::Emitted { sub });
    assert!(end.is_empty(), "the child is not seen: {end:?}");
    // c's first call: it is a member, from the parent that made it
    born(&mut tr, c, Some(p));
    assert_eq!(tr.route(c), Some(sub));
    assert_eq!(
        tr.apply(Input::Gone { task: c }),
        [Output::EndStream {
            sub,
            complete: true
        }]
    );
}

// [D] pure (N5): a call that is answered and not yet emitted holds the stream: the end is the output of its `Emitted`,
// after its event
#[test]
fn an_answered_call_not_yet_emitted_holds_the_end_of_the_stream() {
    let mut tr = Tree::default();
    let (a, b) = (thread(10, 10), thread(11, 10));
    born(&mut tr, a, None);
    let sub = installed(&mut tr, a, 1);
    born(&mut tr, b, Some(a));
    assert_eq!(tr.route(b), Some(sub));
    // b's open is answered; a's exit_group is handled in the meantime
    let counted = [Output::Call {
        to: Some(sub),
        counted: true,
    }];
    assert_eq!(notified(&mut tr, b, 2), counted);
    assert_eq!(notified(&mut tr, a, 3), counted);
    assert!(tr.apply(Input::Gone { task: a }).is_empty());
    assert!(tr.apply(Input::Gone { task: b }).is_empty());
    assert!(
        tr.apply(Input::Emitted { sub }).is_empty(),
        "a call is still in flight"
    );
    assert_eq!(
        tr.apply(Input::Emitted { sub }),
        [Output::EndStream {
            sub,
            complete: true
        }],
        "the last emit ends it"
    );
}

// [D] pure (N6): a task is a member from its first sight, whatever its first call was: `Born` is the one writer
#[test]
fn a_child_is_a_member_from_its_first_sight_by_its_parent() {
    let mut tr = Tree::default();
    let (p, c) = (t(10), t(11));
    born(&mut tr, p, None);
    let sub = installed(&mut tr, p, 1);
    tr.apply(Input::Notified {
        task: p,
        forks: true,
    });
    born(&mut tr, c, Some(p));
    assert_eq!(tr.route(c), Some(sub));
}

// [D] pure (N9, older children): a child that the installer made before it installed is in no subscription, and a
// task of another process that has no ancestor in it is not a member of the installer's
#[test]
fn a_task_made_before_the_install_and_an_unrelated_task_are_no_members() {
    let mut tr = Tree::default();
    let (p, old, sibling) = (t(10), t(11), t(20));
    born(&mut tr, p, None);
    tr.apply(Input::Notified {
        task: p,
        forks: true,
    });
    // the caller reads the installer's children before the install: the child is learned, in no subscription
    tr.apply(Input::Learned {
        child: old.tid,
        parent: p,
    });
    let sub = installed(&mut tr, p, 2);
    born(&mut tr, old, Some(p));
    born(&mut tr, sibling, None);
    assert_eq!(tr.route(old), None, "forked before the install");
    assert_eq!(tr.route(sibling), None, "no ancestor in it");
    assert_eq!(tr.route(p), Some(sub));
}

/// Two threads of one process: `q` is in a subscription (it installed), `p` is not.
fn two_threads() -> (Tree, TaskId, TaskId, SubId) {
    let mut tr = Tree::default();
    let (p, q) = (t(10), thread(11, 10));
    born(&mut tr, p, None);
    born(&mut tr, q, Some(p));
    let sub = installed(&mut tr, q, 1);
    (tr, p, q, sub)
}

// [D] pure (N9, threads, the clear case): each new thread is a member of what covered the thread that cloned it, when
// one thread cloned and the other did not. The sibling heuristic "the thread that was seen last" is not used.
#[test]
fn a_new_thread_has_the_membership_of_the_thread_that_cloned_it() {
    let (mut tr, p, q, sub) = two_threads();
    // `q` (in the subscription) clones; its child is seen after that
    tr.apply(Input::Notified {
        task: q,
        forks: true,
    });
    let d = thread(13, 10);
    born(&mut tr, d, Some(p));
    assert_eq!(tr.route(d), Some(sub), "cloned by a member");
    // `p` (in none) clones; its child is seen after that, though `q` was seen later than `p`
    tr.apply(Input::Notified {
        task: p,
        forks: true,
    });
    let c = thread(12, 10);
    born(&mut tr, c, Some(q));
    assert_eq!(tr.route(c), None, "cloned by a thread that is in none");
}

// [D] pure: a call that makes a task and goes away before its answer (a signal) made none, so its note is taken back. Left
// there, the next new thread of the process takes it for its creator's: a thread that `p` (in none) made would be a member
// of `q`'s subscription. An earlier call's note stays.
#[test]
fn an_aborted_fork_leaves_no_note_for_the_next_new_thread() {
    let (mut tr, p, q, sub) = two_threads();
    let forks = |tr: &mut Tree, task: TaskId| tr.apply(Input::Notified { task, forks: true });
    forks(&mut tr, q);
    tr.apply(Input::ForkAborted { task: q });
    forks(&mut tr, p);
    let c = thread(12, 10);
    born(&mut tr, c, Some(p));
    assert_eq!(tr.route(c), None, "made by a thread that is in none");
    // the call that was answered keeps its note when the next one aborts
    forks(&mut tr, q);
    forks(&mut tr, q);
    tr.apply(Input::ForkAborted { task: q });
    assert_eq!(tr.fork_notes(q.tid), 1);
    let d = thread(13, 10);
    born(&mut tr, d, Some(p));
    assert_eq!(tr.route(d), Some(sub), "made by the member");
}

// [D] pure (N9, threads, the ambiguous case): two threads of one process clone at the same time, one is a member and
// one is not: nobody can tell which child is whose, so each child is a member (the wider record is the safe side: the
// stream of a subscription never lacks a call of its own tasks; an extra call only widens it)
#[test]
fn a_new_thread_whose_creator_is_not_certain_is_a_member_of_the_candidates_subscription() {
    let (mut tr, p, q, sub) = two_threads();
    tr.apply(Input::Notified {
        task: p,
        forks: true,
    });
    tr.apply(Input::Notified {
        task: q,
        forks: true,
    });
    let (c, d) = (thread(12, 10), thread(13, 10));
    born(&mut tr, c, Some(p));
    born(&mut tr, d, Some(p));
    assert_eq!(tr.route(c), Some(sub), "might be q's");
    assert_eq!(tr.route(d), Some(sub), "might be q's");
}

// [D] pure (N9, threads, two subscriptions): two threads of one process are in two different subscriptions and both
// clone at the same moment: the new thread is in one of them at most, so both streams are marked, and each ends as
// incomplete (the recorder then keys the whole tree), not as complete
#[test]
fn a_thread_that_could_belong_to_two_subscriptions_makes_both_streams_incomplete() {
    let mut tr = Tree::default();
    let (p, q) = (t(10), thread(11, 10));
    born(&mut tr, p, None);
    born(&mut tr, q, Some(p));
    let a = installed(&mut tr, p, 1);
    let b = installed(&mut tr, q, 2);
    assert_ne!(a, b);
    tr.apply(Input::Notified {
        task: p,
        forks: true,
    });
    tr.apply(Input::Notified {
        task: q,
        forks: true,
    });
    let c = thread(12, 10);
    born(&mut tr, c, Some(p));
    assert_eq!(tr.route(c), Some(a.min(b)), "in one of them");
    tr.apply(Input::Emitted { sub: a });
    tr.apply(Input::Emitted { sub: b });
    let mut ends = Vec::new();
    for task in [p, q, c] {
        ends.extend(tr.apply(Input::Gone { task }));
    }
    ends.sort_by_key(|o| match o {
        Output::EndStream { sub, .. } => *sub,
        _ => u64::MAX,
    });
    assert_eq!(
        ends,
        [
            Output::EndStream {
                sub: a,
                complete: false
            },
            Output::EndStream {
                sub: b,
                complete: false
            }
        ]
    );
}

// [D] pure (N9, threads, creator never seen): a thread of a process whose threads no call showed is a member of what
// covers the process's threads (the safe side), not of none
#[test]
fn a_thread_with_no_creator_seen_joins_the_threads_that_are_members() {
    let (mut tr, _p, _q, sub) = two_threads();
    let e = thread(14, 10);
    born(&mut tr, e, None);
    assert_eq!(tr.route(e), Some(sub));
}

// [D] pure (N9, pid reuse): a new task with the tid of a gone member is no member
#[test]
fn a_reused_tid_is_another_task() {
    let mut tr = Tree::default();
    let p = t(10);
    born(&mut tr, p, None);
    let sub = installed(&mut tr, p, 1);
    let again = TaskId {
        start: p.start + 7,
        ..p
    };
    // the old member is gone with its tid: that was the last one
    assert_eq!(
        tr.apply(Input::Born {
            task: again,
            parent: None
        }),
        [Output::EndStream {
            sub,
            complete: true
        }]
    );
    assert_eq!(tr.route(again), None);
    // the old task's end is nobody's end of the new one
    assert_eq!(
        tr.apply(Input::Gone { task: p }),
        Vec::<Output>::new(),
        "the record is the new task's"
    );
}

// [D] pure (restart story): a stop ends every open stream incomplete; the kernel's hang-up ends them complete
#[test]
fn a_stop_ends_streams_incomplete_and_a_hangup_complete() {
    for (input, complete) in [(Input::Stop, false), (Input::Hup, true)] {
        let mut tr = Tree::default();
        let p = t(10);
        born(&mut tr, p, None);
        let sub = installed(&mut tr, p, 1);
        assert_eq!(tr.apply(input), [Output::EndStream { sub, complete }]);
        assert_eq!(tr.state(sub), Some(SubState::Ending { complete }));
        tr.apply(Input::PumpEnded { sub });
        assert_eq!(tr.state(sub), Some(SubState::Ended));
        assert!(!tr.open());
    }
}

// [D] pure (F2 of the 2026-12-21 review): the pump tells the tree that the inner said `Hello` and that it ended; neither
// decides an end. A pump that ended before its stream (the inner closed its socket) leaves the stream's members in it: a
// second install of one is still refused, as by a real listener above the task, and its calls go to no stream
#[test]
fn the_pump_tells_its_hello_and_its_end_and_its_members_stay_members() {
    let mut tr = Tree::default();
    let p = t(10);
    born(&mut tr, p, None);
    let sub = installed(&mut tr, p, 1);
    assert!(tr.apply(Input::Hello { sub }).is_empty());
    assert!(tr.subs[&sub].heard);
    assert_eq!(
        tr.state(sub),
        Some(SubState::Installed),
        "a hello ends nothing"
    );
    assert!(tr.apply(Input::PumpEnded { sub }).is_empty());
    assert_eq!(tr.state(sub), Some(SubState::Ended));
    assert_eq!(
        tr.apply(Input::Install { task: p, notif: 2 }),
        [Output::Busy],
        "a member of a stream whose pump ended installs again"
    );
    assert_eq!(
        tr.route(p),
        None,
        "a call of the member goes to a pump that is gone"
    );
}

// the model --------------------------------------------------------------------------------------------------------

/// What the kernel does with the `ADDFD` of an install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Res {
    Ok,
    /// The task went.
    Gone,
    /// `EBADF`.
    Failed,
}

/// A task as the kernel has it.
struct K {
    task: TaskId,
    parent: Option<usize>,
    alive: bool,
    /// The tree was told of it (its first call was handled).
    seen: bool,
    /// Whether the tree was told that it is gone.
    told_gone: bool,
    /// What covers it: the subscription of the install that it or an ancestor made before the call that made it.
    cover: Option<SubId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Open,
    Fork,
    Exit,
    Install,
}

/// One answering thread's work on one notification, in steps that other threads' steps interleave with.
struct Exec {
    who: usize,
    kind: Kind,
    notif: u64,
    step: usize,
    res: Res,
    counted: Option<SubId>,
    /// Where the call's events go: the tree's answer to its notification.
    route: Option<SubId>,
    sub: Option<SubId>,
    /// What covered the task when its call was answered (the kernel's truth).
    cover_at_answer: Option<SubId>,
    /// The kernel removed this notification (a signal).
    removed: bool,
    /// The decision of the install, for the model to compare.
    busy: bool,
    /// What the kernel did with the install's `ADDFD` (step 2), told to the tree only at step 3: `SEND` wakes the task
    /// first, so its next call may be notified in between.
    addfd: Option<AddFd>,
}

impl Exec {
    /// The kernel has the answer: the step that answers is done (step 1 of a plain call, step 2, the `ADDFD`, of an
    /// install; a refused install jumps past it).
    fn answered(&self) -> bool {
        match self.kind {
            Kind::Install => self.step > 2,
            _ => self.step > 1,
        }
    }
}

#[derive(Default)]
struct World {
    ks: Vec<K>,
    execs: Vec<Exec>,
    notif: u64,
    /// Streams that ended: sub to complete.
    ended: BTreeMap<SubId, bool>,
    delivered: BTreeMap<SubId, u32>,
    served: BTreeSet<SubId>,
    installed_ok: BTreeSet<SubId>,
    next_tid: u32,
}

impl World {
    /// The task waits in a call that is not answered yet. Once its call is answered the kernel runs the task again, so
    /// its next call (an exit too) may be notified and handled before the answered call's events go out.
    fn busy(&self, i: usize) -> bool {
        self.execs
            .iter()
            .any(|e| e.who == i && !e.removed && !e.answered())
    }

    fn unseen_children(&self, i: usize) -> bool {
        self.ks
            .iter()
            .any(|k| k.parent == Some(i) && k.alive && !k.seen)
    }

    /// Takes the outputs of an input: the model's checks of each.
    fn outputs(&mut self, e: Option<usize>, out: Vec<Output>) {
        for o in out {
            match (o, e) {
                (Output::Call { to, counted }, Some(e)) => {
                    if counted {
                        // or for the pending subscription of an install that never took (a restarted install's call):
                        // that subscription is dropped, and its count with it
                        let cover = self.ks[self.execs[e].who].cover;
                        assert!(
                            to == cover || to.is_some_and(|s| !self.installed_ok.contains(&s)),
                            "a call is counted for the subscription that covers its task ({to:?}, {cover:?})"
                        );
                        self.execs[e].counted = to;
                    }
                    self.execs[e].route = to;
                }
                (Output::Serve(s), Some(e)) => {
                    assert!(
                        self.ks[self.execs[e].who].cover.is_none(),
                        "an install of a covered task is served"
                    );
                    self.served.insert(s);
                    self.execs[e].sub = Some(s);
                }
                (Output::Busy, Some(e)) => {
                    assert!(
                        self.ks[self.execs[e].who].cover.is_some(),
                        "an install of a task that no subscription covers is refused"
                    );
                    self.execs[e].busy = true;
                }
                (Output::EndStream { sub, complete }, _) => {
                    assert!(
                        self.ended.insert(sub, complete).is_none(),
                        "a stream ends once"
                    );
                    if complete {
                        let alive = self.ks.iter().any(|k| k.alive && k.cover == Some(sub));
                        assert!(!alive, "a complete end with a covered task alive");
                        // the call whose `Emitted` ends the stream is the one that is over now
                        let in_flight = self
                            .execs
                            .iter()
                            .enumerate()
                            .any(|(i, x)| Some(i) != e && x.cover_at_answer == Some(sub));
                        assert!(!in_flight, "a complete end with a covered call in flight");
                    }
                }
                (Output::Drop(_) | Output::Refuse { .. }, _) => {}
                (other, None) => panic!("{other:?} with no call"),
            }
        }
    }
}

/// One step of execution `e`. False: it is over.
fn step(w: &mut World, tree: &mut Tree, e: usize) -> bool {
    let (who, kind, step) = (w.execs[e].who, w.execs[e].kind, w.execs[e].step);
    w.execs[e].step += 1;
    let task = w.ks[who].task;
    let notif = w.execs[e].notif;
    match (kind, step) {
        // the first sight, and the notification
        (_, 0) => {
            if !w.ks[who].seen {
                w.ks[who].seen = true;
                let parent = w.ks[who]
                    .parent
                    .filter(|p| w.ks[*p].seen)
                    .map(|p| w.ks[p].task);
                let out = tree.apply(Input::Born { task, parent });
                w.outputs(Some(e), out);
            }
            let out = tree.apply(Input::Notified {
                task,
                forks: kind == Kind::Fork,
            });
            w.outputs(Some(e), out);
            true
        }
        (Kind::Open, 1) | (Kind::Fork, 1) | (Kind::Exit, 1) => {
            // the answer: the kernel runs the call
            w.execs[e].cover_at_answer = w.ks[who].cover;
            match kind {
                Kind::Fork => {
                    let tid = w.next_tid;
                    w.next_tid += 1;
                    let cover = w.ks[who].cover;
                    w.ks.push(K {
                        task: t(tid),
                        parent: Some(who),
                        alive: true,
                        seen: false,
                        told_gone: false,
                        cover,
                    });
                }
                Kind::Exit => w.ks[who].alive = false,
                _ => {}
            }
            true
        }
        (Kind::Open | Kind::Exit, 2) => {
            // the event: it goes where the tree's answer to the notification said (never asked again now, when the
            // task may be gone), which is where the kernel covered it at the answer
            let at = w.execs[e].cover_at_answer;
            // or to the pending subscription of an install that never took (its `ADDFD` failed or was removed after the
            // call was notified): that subscription is dropped with its pump, so the event reaches no stream, as no
            // subscription covers the task
            let route = w.execs[e].route;
            let dropped = route.is_some_and(|s| !w.installed_ok.contains(&s));
            assert!(
                route == at || dropped && at.is_none(),
                "an event of {task:?} goes to the subscription that covers it ({route:?}, {at:?})"
            );
            if let Some(s) = at {
                assert!(
                    !w.ended.contains_key(&s),
                    "an event after the end of its stream (N5)"
                );
                *w.delivered.entry(s).or_default() += 1;
            }
            true
        }
        (Kind::Exit, 3) => {
            // the children of the task are read before it is gone
            let kids: Vec<TaskId> =
                w.ks.iter()
                    .filter(|k| k.parent == Some(who) && k.alive && !k.seen)
                    .map(|k| k.task)
                    .collect();
            for c in kids {
                let out = tree.apply(Input::Learned {
                    child: c.tid,
                    parent: task,
                });
                w.outputs(Some(e), out);
            }
            true
        }
        (Kind::Exit, 4) => {
            w.ks[who].told_gone = true;
            let out = tree.apply(Input::Gone { task });
            w.outputs(Some(e), out);
            true
        }
        (Kind::Fork, 2) | (Kind::Open | Kind::Exit, 3 | 5) => emitted(w, tree, e),
        (Kind::Install, 1) => {
            let out = tree.apply(Input::Install { task, notif });
            w.outputs(Some(e), out);
            // a refused install is answered with `continue`: the kernel gives `EBUSY`
            if w.execs[e].busy {
                w.execs[e].step = 4;
            }
            true
        }
        (Kind::Install, 2) => {
            // the `ADDFD`: the kernel. With `SEND` it answers the call, so the task runs again from here
            let removed = w.execs[e].removed;
            let result = if removed {
                AddFd::Gone
            } else {
                let sub = w.execs[e].sub.expect("served");
                match w.execs[e].res {
                    Res::Ok => {
                        w.ks[who].cover = Some(sub);
                        w.installed_ok.insert(sub);
                        AddFd::Ok
                    }
                    Res::Gone => {
                        w.ks[who].alive = false;
                        AddFd::Gone
                    }
                    Res::Failed => AddFd::Failed(libc::EBADF),
                }
            };
            w.execs[e].addfd = Some(result);
            true
        }
        (Kind::Install, 3) => {
            // the answering thread tells the tree what the kernel did, after the task may have run on
            let sub = w.execs[e].sub.expect("served");
            let result = w.execs[e].addfd.expect("the ADDFD was done");
            let out = tree.apply(Input::AddfdDone {
                task,
                notif,
                sub,
                result,
            });
            w.outputs(Some(e), out);
            true
        }
        (Kind::Install, 4) => emitted(w, tree, e),
        _ => false,
    }
}

fn emitted(w: &mut World, tree: &mut Tree, e: usize) -> bool {
    if let Some(s) = w.execs[e].counted {
        let out = tree.apply(Input::Emitted { sub: s });
        w.outputs(Some(e), out);
    }
    false
}

/// Runs a script against the tree: the ops start in order whenever their task is free, and the scheduler picks the
/// next step among at most three answering threads at each point.
fn run(ops: &[(u8, u8, u8)], picks: &[u8]) {
    let mut w = World {
        next_tid: 101,
        ..World::default()
    };
    w.ks.push(K {
        task: t(100),
        parent: None,
        alive: true,
        seen: false,
        told_gone: false,
        cover: None,
    });
    let mut tree = Tree::default();
    let (mut pc, mut pi) = (0usize, 0usize);
    let mut pick = |n: usize| {
        let p = picks.get(pi % picks.len().max(1)).copied().unwrap_or(0);
        pi += 1;
        usize::from(p) % n.max(1)
    };
    let mut guard = 0;
    loop {
        guard += 1;
        assert!(guard < 10_000, "the schedule does not end");
        let can_start = pc < ops.len() && w.execs.len() < 3;
        let n = w.execs.len() + usize::from(can_start);
        if n == 0 {
            if pc >= ops.len() {
                break;
            }
            // no op was startable: skip it
            pc += 1;
            continue;
        }
        let c = pick(n);
        if c == w.execs.len() {
            // start the next op, when its task can run it now
            let (kind, who, extra) = ops[pc];
            pc += 1;
            let who = usize::from(who) % w.ks.len();
            let res = match extra % 3 {
                0 => Res::Ok,
                1 => Res::Gone,
                _ => Res::Failed,
            };
            let free = w.ks[who].alive && !w.busy(who);
            let op = match kind % 6 {
                0 if free && w.ks.len() < 6 => Some(Kind::Fork),
                1 if free => Some(Kind::Open),
                2 if free && !w.unseen_children(who) => Some(Kind::Install),
                3 if free => Some(Kind::Exit),
                _ => None,
            };
            match (kind % 6, op) {
                (4, _) => {
                    // a signal: the install in the middle of its answer is removed and its call comes again
                    let found = w
                        .execs
                        .iter()
                        .position(|x| x.kind == Kind::Install && x.step == 2 && !x.removed);
                    if let Some(i) = found {
                        w.execs[i].removed = true;
                        let who = w.execs[i].who;
                        w.notif += 1;
                        w.execs.push(Exec {
                            who,
                            kind: Kind::Install,
                            notif: w.notif,
                            step: 0,
                            res: Res::Ok,
                            counted: None,
                            route: None,
                            sub: None,
                            cover_at_answer: None,
                            removed: false,
                            busy: false,
                            addfd: None,
                        });
                    }
                }
                (5, _) => {
                    // a kill: the task ends with no notified `exit_group`; the tree is not told; not while it has
                    // children that no call has shown (their parent is unknown after it)
                    if free && who != 0 && !w.unseen_children(who) {
                        w.ks[who].alive = false;
                    }
                }
                (_, Some(kind)) => {
                    w.notif += 1;
                    w.execs.push(Exec {
                        who,
                        kind,
                        notif: w.notif,
                        step: 0,
                        res,
                        counted: None,
                        route: None,
                        sub: None,
                        cover_at_answer: None,
                        removed: false,
                        busy: false,
                        addfd: None,
                    });
                }
                _ => {}
            }
            continue;
        }
        // the install gate: an install's decision waits while another install is between its decision and its result
        let mut c = c;
        if w.execs[c].kind == Kind::Install
            && w.execs[c].step == 1
            && let Some(holder) = w
                .execs
                .iter()
                .position(|x| x.kind == Kind::Install && matches!(x.step, 2 | 3))
        {
            c = holder;
        }
        if !step(&mut w, &mut tree, c) {
            w.execs.remove(c);
        }
    }
    // the end: the kernel says that no task is left
    for k in &mut w.ks {
        k.alive = false;
    }
    let left: Vec<usize> = (0..w.ks.len())
        .filter(|i| w.ks[*i].seen && !w.ks[*i].told_gone)
        .collect();
    for i in left {
        let out = tree.apply(Input::Gone { task: w.ks[i].task });
        w.outputs(None, out);
    }
    let out = tree.apply(Input::Hup);
    w.outputs(None, out);
    for s in &w.installed_ok {
        assert!(w.ended.contains_key(s), "stream {s} never ended (a hang)");
        assert!(w.ended[s], "stream {s} ended incomplete");
    }
    for s in tree.subs.keys() {
        assert!(
            !matches!(tree.state(*s), Some(SubState::Pending { .. })),
            "a pending subscription is left"
        );
    }
}

// [D] pure (r06, run cd-c2), one fixed order of the model: task 100 installs, its open is answered, and then its exit
// runs on another answering thread up to the tree's `Gone` before the open's events go out. The open's event goes to
// the stream that covered the task when the open was answered.
#[test]
fn an_answered_open_whose_task_exits_first_still_reaches_its_stream() {
    // install, open, exit, all by task 100 (the install's `ADDFD` succeeds)
    let ops = [(2, 0, 0), (1, 0, 0), (3, 0, 0)];
    let picks = [
        0, // start the install
        0, 0, 0, 0, 0, // its notification, decision, `ADDFD`, its result told, end
        0, // start the open
        0, 0, // its notification and answer: task 100 runs again
        1, // start the exit
        1, 1, 1, 1, 1, // its notification, answer, events, children, `Gone`
        0, 0, 0, 0, 0, 0, // then the open's events, and the rest
    ];
    run(&ops, &picks);
}

// [D] pure (r06, b11-fz-rc1 and c43-pre1), one fixed order of the model: the install's `ADDFD` with `SEND` answers the
// call, so task 100 runs on and its open is notified before the answering thread tells the tree the `ADDFD`'s result.
// Then its exit runs to the tree's `Gone` before the open's events go out. The open is a call of the subscription: it
// holds the stream's end, and its event reaches the stream.
#[test]
fn an_open_notified_before_the_install_result_is_told_still_reaches_its_stream() {
    // install, open, exit, all by task 100 (the install's `ADDFD` succeeds)
    let ops = [(2, 0, 0), (1, 0, 0), (3, 0, 0)];
    let picks = [
        0, // start the install
        0, 0, 0, // its notification, decision, `ADDFD`: task 100 runs again
        1, // start the open
        1, 1, // its notification (the install is still pending in the tree) and its answer
        0, 0, // the install's result is told, and the install ends
        1, // start the exit
        1, 1, 1, 1, 1, 1, // its notification, answer, events, children, `Gone`, end
        0, 0, 0, 0, 0, 0, // then the open's events, and the rest
    ];
    run(&ops, &picks);
}

// [D] pure (the c46 gate), one fixed order of the model: the install's `ADDFD` fails, and task 100's open is notified
// before the answering thread tells the tree the result. The open is routed to the pending subscription; the failure
// drops that subscription, so the open's event reaches no stream, as no subscription covers the task.
#[test]
fn an_open_notified_before_a_failed_install_is_told_reaches_no_stream() {
    // install (its `ADDFD` fails), then open, by task 100
    let ops = [(2, 0, 2), (1, 0, 0)];
    let picks = [
        0, // start the install
        0, 0, 0, // its notification, decision, `ADDFD` (it fails): task 100 runs again
        1, // start the open
        1, // its notification (the install is still pending in the tree)
        0,
        0, // the install's result is told (the subscription is dropped), and the install ends
        0, 0, 0, 0, // the open's answer, its event, and the rest
    ];
    run(&ops, &picks);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    // [D] pure: over random scripts of forks, calls, installs, exits, signals and kills, and random orders of three
    // answering threads' steps: an install is served when no subscription covers its task; an event goes where the
    // kernel covers its task and never after its stream's end; a stream ends complete only when no covered task is
    // alive and no covered call is in flight; every installed stream ends
    #[test]
    fn the_tree_agrees_with_the_kernels_covers_over_any_legal_order(
        ops in proptest::collection::vec((0u8..6, 0u8..6, 0u8..3), 1..40),
        picks in proptest::collection::vec(any::<u8>(), 1..200),
    ) {
        run(&ops, &picks);
    }
}
