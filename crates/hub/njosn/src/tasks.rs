//! The task table: every task the listener has seen, keyed by its tid, each with a pidfd. A notification of a tid whose
//! pidfd says that the task has ended is a first sight, so a reused pid never takes an old entry (F2) and no timer is
//! needed. The table owns what is known of a task between its calls: its parent, its program, its view and its root.
//! One `saman` mutex; no guard is alive across a read of `/proc`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use forseti::recorded::{Loss, LossReason};
use saman::Blocking;

use crate::event::{Event, TaskId};
use crate::forward::Note;
use crate::nest::{Input, Output, SubId, Tree};

/// The most of a task's `/proc/<tid>/status` and `stat` that is read.
const PROC_CAP: u64 = 1 << 16;
/// The most ancestors that a first sight walks.
const ANCESTORS_MAX: usize = 64;
/// `PIDFD_THREAD` (Linux 6.9): the pidfd of a thread, not only of a thread group leader.
const PIDFD_THREAD: u32 = 0x80;

/// The mount view of a task: its mount namespace and the identity of its root directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct View {
    ns: (u64, u64),
    root: (u64, u64),
}

/// What `/proc` says of a task.
#[derive(Clone, Copy, Debug)]
struct Info {
    tgid: u32,
    ppid: u32,
    start: u64,
}

/// An `execve` that was notified and is not confirmed yet.
#[derive(Clone, Debug)]
pub(crate) struct PendingExec {
    /// The program, canonical in the task's root.
    pub exe: PathBuf,
    pub argv: Vec<OsString>,
    /// `/proc/<tid>/exe` before the call.
    pub before: Option<PathBuf>,
}

struct Entry {
    id: TaskId,
    pidfd: Option<OwnedFd>,
    /// The task's root, opened for the resolution of its paths; not kept for a task whose view was changed.
    root: Option<Arc<OwnedFd>>,
    /// A notified call changed (or may have changed) the task's view: check it at each notification.
    watch_view: bool,
    /// The task's view is not the baseline: its reads are not recorded.
    foreign: bool,
    /// The task forked since its children were last read.
    forked: bool,
    exe: Option<PathBuf>,
    pending: Option<PendingExec>,
}

#[derive(Default)]
struct Inner {
    by_tid: HashMap<u32, Entry>,
    /// Any tid of a thread group, to find the process of a parent pid.
    by_tgid: HashMap<u32, u32>,
    /// Children that a parent was seen to have, before they were seen themselves: pid to parent.
    learned: HashMap<u32, Learn>,
    baseline: Option<View>,
    /// The subscriptions and the members of the outer listener's nesting: one state, written by `Tree::apply` only.
    nest: Tree,
}

/// A child that a parent was seen to have before the child's first call.
struct Learn {
    parent: TaskId,
    /// To see the child end without a call: a child that is killed before its first call has no other end.
    pidfd: Option<OwnedFd>,
}

/// The table.
#[derive(Default)]
pub(crate) struct Tasks {
    /// Shared with the pump threads' notes ([`Tasks::notes`]).
    inner: Arc<Mutex<Inner>>,
}

/// An event that the table made, with the stream that gets it: decided by the tree under the table's lock, in the step
/// that made the event, and never asked again when it is sent.
#[derive(Debug)]
pub(crate) struct Routed {
    pub to: Option<SubId>,
    pub event: Event,
}

/// What a notification's tid is.
pub(crate) struct Sighting {
    pub task: TaskId,
    /// Events of a first sight, in order: `Gone` of a reused tid's old task, `Born`, `Loss(ForeignView)`.
    pub events: Vec<Routed>,
    /// The task's view is foreign: its calls are not read.
    pub foreign: bool,
    pub watch_view: bool,
    /// What the nesting tree decided at a first sight (an old task of a reused tid may end a stream).
    pub outs: Vec<Output>,
}

/// The id of a child that was learned and never seen: its start is not known.
fn placeholder(pid: u32) -> TaskId {
    TaskId {
        tid: pid,
        tgid: pid,
        start: 0,
    }
}

fn proc_string(b: &Blocking, tid: u32, file: &str) -> Option<String> {
    eitri::read_string(b, Path::new(&format!("/proc/{tid}/{file}")), PROC_CAP).ok()
}

fn read_info(b: &Blocking, tid: u32) -> Option<Info> {
    let status = proc_string(b, tid, "status")?;
    let field = |name: &str| -> Option<u32> {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.trim().parse().ok())
    };
    let stat = proc_string(b, tid, "stat")?;
    Some(Info {
        tgid: field("Tgid:")?,
        ppid: field("PPid:")?,
        start: start_field(&stat)?,
    })
}

/// The start time (field 22 of `/proc/<tid>/stat`): `pid (comm) state ppid ...`, where the comm may hold spaces and
/// parentheses, so the fields are counted after the last `)`.
fn start_field(stat: &str) -> Option<u64> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(19)?.parse().ok()
}

/// The identity of task `tid` now, from `/proc`.
pub(crate) fn id_of(b: &Blocking, tid: u32) -> Option<TaskId> {
    let i = read_info(b, tid)?;
    Some(TaskId {
        tid,
        tgid: i.tgid,
        start: i.start,
    })
}

fn open_pidfd(tid: u32) -> Option<OwnedFd> {
    use rustix::process::{Pid, PidfdFlags};
    let pid = Pid::from_raw(i32::try_from(tid).ok()?)?;
    rustix::process::pidfd_open(pid, PidfdFlags::from_bits_retain(PIDFD_THREAD))
        .or_else(|_| rustix::process::pidfd_open(pid, PidfdFlags::empty()))
        .ok()
}

/// The task has ended (its pidfd is readable).
fn pidfd_ended(fd: &OwnedFd) -> bool {
    let mut p = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd; a zero timeout never blocks.
    let r = unsafe { libc::poll(&mut p, 1, 0) };
    r > 0 && p.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0
}

/// The identity of what a `/proc` link points to.
fn ident(_b: &Blocking, path: &str) -> Option<(u64, u64)> {
    let st = rustix::fs::stat(path).ok()?;
    Some((st.st_dev, st.st_ino))
}

pub(crate) fn view_of(b: &Blocking, tid: u32) -> Option<View> {
    Some(View {
        ns: ident(b, &format!("/proc/{tid}/ns/mnt"))?,
        root: ident(b, &format!("/proc/{tid}/root"))?,
    })
}

impl Tasks {
    /// The task behind `tid`, known or seen for the first time.
    pub(crate) fn see(&self, b: &Blocking, tid: u32) -> Option<Sighting> {
        // what the table knows of this tid: the sighting of the same task, or the id to check by its start time
        let known = {
            let g = saman::lock(&self.inner);
            g.by_tid.get(&tid).map(|e| {
                match &e.pidfd {
                    Some(fd) => (!pidfd_ended(fd)).then_some(Sighting {
                        task: e.id,
                        events: Vec::new(),
                        foreign: e.foreign,
                        watch_view: e.watch_view,
                        outs: Vec::new(),
                    }),
                    // no pidfd of a thread (before Linux 6.9): the start time says whether the tid is another task
                    None => Some(Sighting {
                        task: e.id,
                        events: Vec::new(),
                        foreign: false,
                        watch_view: false,
                        outs: Vec::new(),
                    }),
                }
                .map(|s| (s, e.pidfd.is_none()))
            })
        };
        if let Some(Some((s, no_pidfd))) = known {
            return if no_pidfd {
                self.see_without_pidfd(b, tid, s.task)
            } else {
                Some(s)
            };
        }
        self.first_sight(b, tid)
    }

    /// A tid that is new, or that is another task than the table's entry (a reused tid): the entry's task ends.
    fn first_sight(&self, b: &Blocking, tid: u32) -> Option<Sighting> {
        let mut watch = false;
        let mut foreign = false;
        // open the pidfd before the reads, so the identity cannot move under them
        let pidfd = open_pidfd(tid);
        let info = read_info(b, tid)?;
        let id = TaskId {
            tid,
            tgid: info.tgid,
            start: info.start,
        };
        let parent = self.parent_of(b, id, info.ppid);
        let view = view_of(b, tid);
        let exe = eitri::fs::read_link(b, format!("/proc/{tid}/exe")).ok();
        let mut events = Vec::new();
        let mut g = saman::lock(&self.inner);
        // the old task's end goes to its stream, read before the new task's sight changes the tid's record
        let old = g.by_tid.remove(&tid).map(|old| Routed {
            to: g.nest.route(old.id),
            event: Event::Gone { task: old.id },
        });
        events.push(Event::Born { task: id, parent });
        match (g.baseline, view) {
            (None, Some(v)) => g.baseline = Some(v),
            (Some(base), Some(v)) if base != v => {
                foreign = true;
                watch = true;
                events.push(Event::Loss {
                    task: Some(id),
                    loss: Loss {
                        reason: LossReason::ForeignView,
                        path: None,
                    },
                });
            }
            (_, None) => {
                // the task's view cannot be read: it is gone, or not visible
                foreign = true;
                events.push(Event::Loss {
                    task: Some(id),
                    loss: Loss {
                        reason: LossReason::PidInvisible,
                        path: None,
                    },
                });
            }
            _ => {}
        }
        // the child is seen itself now: the tree takes its membership from its parent's record, at once
        if id.tid == id.tgid {
            g.learned.remove(&id.tgid);
        }
        let outs = g.nest.apply(Input::Born { task: id, parent });
        // the new task's events go to the stream that it was born into
        let to = g.nest.route(id);
        let events = old
            .into_iter()
            .chain(events.into_iter().map(|event| Routed { to, event }))
            .collect();
        g.by_tgid.insert(id.tgid, tid);
        g.by_tid.insert(
            tid,
            Entry {
                id,
                pidfd,
                root: None,
                watch_view: watch,
                foreign,
                forked: false,
                exe,
                pending: None,
            },
        );
        Some(Sighting {
            task: id,
            events,
            foreign,
            watch_view: watch,
            outs,
        })
    }

    /// The check of a task with no pidfd: read its start time; another start is another task.
    fn see_without_pidfd(&self, b: &Blocking, tid: u32, id: TaskId) -> Option<Sighting> {
        let info = read_info(b, tid)?;
        if info.start == id.start {
            let g = saman::lock(&self.inner);
            let e = g.by_tid.get(&tid)?;
            return Some(Sighting {
                task: e.id,
                events: Vec::new(),
                foreign: e.foreign,
                watch_view: e.watch_view,
                outs: Vec::new(),
            });
        }
        self.first_sight(b, tid)
    }

    /// The nearest known ancestor of a new task: the parent a fork was seen to make, or the nearest process up the
    /// chain of parents that the table knows. Never `None` while one is known.
    fn parent_of(&self, b: &Blocking, id: TaskId, ppid: u32) -> Option<TaskId> {
        if id.tid != id.tgid {
            // a new thread of a process that is known: its parent is the process
            let g = saman::lock(&self.inner);
            if let Some(tid) = g.by_tgid.get(&id.tgid)
                && let Some(e) = g.by_tid.get(tid)
                && e.id.tid != id.tid
            {
                return Some(e.id);
            }
        }
        let mut p = ppid;
        for _ in 0..ANCESTORS_MAX {
            {
                let g = saman::lock(&self.inner);
                if let Some(l) = g.learned.get(&id.tgid) {
                    return Some(l.parent);
                }
                if p > 1
                    && let Some(tid) = g.by_tgid.get(&p)
                    && let Some(e) = g.by_tid.get(tid)
                    && e.pidfd.as_ref().is_none_or(|fd| !pidfd_ended(fd))
                {
                    return Some(e.id);
                }
                if let Some(l) = g.learned.get(&p) {
                    return Some(l.parent);
                }
            }
            if p <= 1 {
                return None;
            }
            p = read_info(b, p)?.ppid;
        }
        None
    }

    /// The task is about to fork: read its children at its next notification. Told before the answer, because that
    /// notification may come on another answering thread as soon as the call goes on.
    pub(crate) fn note_fork(&self, id: TaskId) {
        if let Some(e) = saman::lock(&self.inner).by_tid.get_mut(&id.tid) {
            e.forked = true;
        }
    }

    /// The fork of `id` went away before its answer: it made no task, so both notes of it go (the table's and the tree's).
    /// The table's note can be cleared with no look at an older fork: [`Tasks::scan_children`] ran at this same notification
    /// before the note was made, and it used up the note of any fork before it.
    pub(crate) fn fork_aborted(&self, id: TaskId) -> Vec<Output> {
        let mut g = saman::lock(&self.inner);
        if let Some(e) = g.by_tid.get_mut(&id.tid).filter(|e| e.id == id) {
            e.forked = false;
        }
        g.nest.apply(Input::ForkAborted { task: id })
    }

    /// Learn the children of `id`'s thread group (once per fork burst): a child that is reparented before its first call
    /// is still attributed to the parent that made it.
    pub(crate) fn scan_children(&self, b: &Blocking, id: TaskId, force: bool) {
        {
            let mut g = saman::lock(&self.inner);
            let Some(e) = g.by_tid.get_mut(&id.tid) else {
                return;
            };
            if !e.forked && !force {
                return;
            }
            e.forked = false;
        }
        let Ok(threads) = eitri::fs::read_dir(b, format!("/proc/{}/task", id.tgid)) else {
            return;
        };
        // (the thread that made the child, the child)
        let mut kids: Vec<(u32, u32)> = Vec::new();
        for t in threads.flatten() {
            let Some(t) = t.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Ok(thread) = t.parse::<u32>() else {
                continue;
            };
            if let Ok(s) = eitri::read_string(
                b,
                Path::new(&format!("/proc/{}/task/{t}/children", id.tgid)),
                PROC_CAP,
            ) {
                kids.extend(
                    s.split_whitespace()
                        .filter_map(|c| c.parse::<u32>().ok())
                        .map(|c| (thread, c)),
                );
            }
        }
        // the pidfds are opened before the lock
        let kids: Vec<(u32, u32, Option<OwnedFd>)> = kids
            .into_iter()
            .map(|(t, k)| (t, k, open_pidfd(k)))
            .collect();
        let mut g = saman::lock(&self.inner);
        for (thread, k, pidfd) in kids {
            if g.by_tgid.contains_key(&k) || g.learned.contains_key(&k) {
                continue;
            }
            // the thread that made the child is the parent where the table knows it
            let parent = g.by_tid.get(&thread).map_or(id, |e| e.id);
            g.learned.insert(k, Learn { parent, pidfd });
            g.nest.apply(Input::Learned { child: k, parent });
        }
    }

    /// The task's root, opened for resolution. Not kept once its view was watched (it may have changed).
    pub(crate) fn root(&self, b: &Blocking, id: TaskId) -> Option<Arc<OwnedFd>> {
        {
            let g = saman::lock(&self.inner);
            let e = g.by_tid.get(&id.tid)?;
            if let Some(r) = &e.root {
                return Some(r.clone());
            }
        }
        let fd = Arc::new(crate::resolve::open_root(b, id.tid).ok()?);
        let mut g = saman::lock(&self.inner);
        let e = g.by_tid.get_mut(&id.tid)?;
        if !e.watch_view {
            e.root = Some(fd.clone());
        }
        Some(fd)
    }

    /// A notified call may change the view of the task: check it from its next notification on. `false`: the task is no
    /// more in the table (another thread of its group exits), so nothing was noted.
    #[must_use]
    pub(crate) fn watch_view(&self, id: TaskId) -> bool {
        let mut g = saman::lock(&self.inner);
        let Some(e) = g.by_tid.get_mut(&id.tid).filter(|e| e.id == id) else {
            return false;
        };
        e.watch_view = true;
        e.root = None;
        true
    }

    /// Check a watched task's view against the baseline; a change makes the task foreign (once, with its loss).
    pub(crate) fn check_view(&self, b: &Blocking, id: TaskId) -> Option<Event> {
        let v = view_of(b, id.tid);
        let mut g = saman::lock(&self.inner);
        let base = g.baseline;
        let e = g.by_tid.get_mut(&id.tid)?;
        if e.foreign || v.is_some() && v == base {
            return None;
        }
        e.foreign = true;
        e.root = None;
        Some(Event::Loss {
            task: Some(id),
            loss: Loss {
                reason: if v.is_none() {
                    LossReason::PidInvisible
                } else {
                    LossReason::ForeignView
                },
                path: None,
            },
        })
    }

    /// An `execve` was notified for `id`: confirm it at the next notification.
    pub(crate) fn set_exec(&self, id: TaskId, exe: PathBuf, argv: Vec<OsString>) {
        if let Some(e) = saman::lock(&self.inner).by_tid.get_mut(&id.tid) {
            let before = e.exe.clone();
            e.pending = Some(PendingExec { exe, argv, before });
        }
    }

    /// The call of `id` went away before its answer: an `execve` that it noted did not run.
    pub(crate) fn exec_aborted(&self, id: TaskId) {
        if let Some(e) = saman::lock(&self.inner).by_tid.get_mut(&id.tid) {
            e.pending = None;
        }
    }

    /// The pending `execve` of `id`, confirmed by `/proc/<tid>/exe`: it changed, or it is the program named. A failed
    /// `execve` leaves the link as it was, so it gives no event.
    pub(crate) fn confirm_exec(&self, b: &Blocking, id: TaskId) -> Option<Event> {
        let pending = {
            let g = saman::lock(&self.inner);
            g.by_tid.get(&id.tid)?.pending.clone()?
        };
        let now = eitri::fs::read_link(b, format!("/proc/{}/exe", id.tid)).ok();
        let mut g = saman::lock(&self.inner);
        let e = g.by_tid.get_mut(&id.tid)?;
        e.pending = None;
        e.exe = now.clone();
        let changed = now != pending.before || now.as_deref() == Some(pending.exe.as_path());
        changed.then_some(Event::Exec {
            task: id,
            exe: pending.exe,
            argv: pending.argv,
        })
    }

    /// A task ends (`exit`), or a whole group (`exit_group`): `Gone` for each, and the entries leave the table.
    ///
    /// In one step under the table's lock: each `Gone` gets the stream of its task, then the tree is told that each task
    /// ended (the events' tasks, and the children that a parent made that ended before their first call, as a
    /// placeholder id with start 0). The caller sends the events first, then carries out the tree's outputs, so a
    /// stream's end frame comes after the `Gone` of its last member.
    pub(crate) fn exited(&self, id: TaskId, group: bool) -> (Vec<Routed>, Vec<Output>) {
        let mut g = saman::lock(&self.inner);
        let tids: Vec<u32> = if group {
            let mut t: Vec<u32> = g
                .by_tid
                .values()
                .filter(|e| e.id.tgid == id.tgid)
                .map(|e| e.id.tid)
                .collect();
            t.sort_unstable();
            t
        } else {
            vec![id.tid]
        };
        let mut out = Vec::new();
        let mut gone = Vec::new();
        for t in tids {
            if let Some(e) = g.by_tid.remove(&t) {
                out.push(Routed {
                    to: g.nest.route(e.id),
                    event: Event::Gone { task: e.id },
                });
                gone.push(e.id);
            }
        }
        if group {
            g.by_tgid.remove(&id.tgid);
            g.learned.remove(&id.tgid);
        }
        // children that ended before their first call: no call of theirs will ever say so
        let mut ended: Vec<u32> = g
            .learned
            .iter()
            .filter(|(_, l)| l.pidfd.as_ref().is_some_and(pidfd_ended))
            .map(|(k, _)| *k)
            .collect();
        ended.sort_unstable();
        for k in ended {
            g.learned.remove(&k);
            gone.push(placeholder(k));
        }
        let outs = gone
            .into_iter()
            .flat_map(|task| g.nest.apply(Input::Gone { task }))
            .collect();
        (out, outs)
    }

    /// The listener ends (`stopped`: by [`crate::Listener::stop`], before every task is gone). In one step under the
    /// table's lock: `Gone` for each task still in the table, by tid, with the stream of its task; then the tree is told:
    /// a stop first (every open stream ends incomplete), then that each task ended (with the children that were learned
    /// and never seen), then the kernel's hangup. The caller sends the events, then carries out the outputs.
    pub(crate) fn drain(&self, stopped: bool) -> (Vec<Routed>, Vec<Output>) {
        let mut g = saman::lock(&self.inner);
        let mut ids: Vec<TaskId> = g.by_tid.values().map(|e| e.id).collect();
        ids.sort();
        g.by_tid.clear();
        g.by_tgid.clear();
        let events = ids
            .iter()
            .map(|&task| Routed {
                to: g.nest.route(task),
                event: Event::Gone { task },
            })
            .collect();
        let mut learned: Vec<u32> = g.learned.keys().copied().collect();
        learned.sort_unstable();
        g.learned.clear();
        let mut outs = Vec::new();
        if stopped {
            outs.extend(g.nest.apply(Input::Stop));
        }
        for task in ids.into_iter().chain(learned.into_iter().map(placeholder)) {
            outs.extend(g.nest.apply(Input::Gone { task }));
        }
        outs.extend(g.nest.apply(Input::Hup));
        (events, outs)
    }

    /// What the pump threads tell the nesting tree (`Hello`, the end of a pump), given to it under the table's lock.
    /// These inputs decide nothing, so they have no outputs to carry out.
    pub(crate) fn notes(&self) -> Note {
        let inner = self.inner.clone();
        Arc::new(move |input| {
            let outs = saman::lock(&inner).nest.apply(input);
            if !outs.is_empty() {
                tracing::debug!(?outs, "a pump's note decided something");
            }
        })
    }

    /// Give the nesting tree an input (its one writer), under the table's lock.
    pub(crate) fn nest(&self, input: Input) -> Vec<Output> {
        saman::lock(&self.inner).nest.apply(input)
    }

    /// What is noted of the forks of `tid`: in the table (its children are to be read), and in the tree (how many).
    #[cfg(test)]
    pub(crate) fn fork_notes(&self, tid: u32) -> (bool, usize) {
        let g = saman::lock(&self.inner);
        (
            g.by_tid.get(&tid).is_some_and(|e| e.forked),
            g.nest.fork_notes(tid),
        )
    }

    /// What the next notification of `tid` finds noted: that its view is watched, and that an `execve` is pending.
    #[cfg(test)]
    pub(crate) fn call_notes(&self, tid: u32) -> (bool, bool) {
        let g = saman::lock(&self.inner);
        g.by_tid
            .get(&tid)
            .map_or((false, false), |e| (e.watch_view, e.pending.is_some()))
    }

    /// The tasks now in the table.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        saman::lock(&self.inner).by_tid.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/proc/self/stat` and `status` of this process parse: the start time and the group are what the kernel says.
    #[test]
    fn a_live_task_reads_as_a_task_id_with_a_start() {
        saman::entry(|b| {
            let tid = rustix::thread::gettid().as_raw_nonzero().get() as u32;
            let info = read_info(b, tid).expect("this task");
            assert_eq!(info.tgid, std::process::id());
            assert!(info.start > 0);
            let t = Tasks::default();
            let s = t.see(b, tid).expect("seen");
            assert_eq!(s.task.tid, tid);
            assert_eq!(s.task.start, info.start);
            assert!(
                matches!(s.events.last().map(|r| &r.event), Some(Event::Born { .. })),
                "{:?}",
                s.events
            );
            // a second look is the same task, with no event
            let again = t.see(b, tid).expect("seen again");
            assert_eq!(again.task, s.task);
            assert!(again.events.is_empty());
            assert_eq!(t.len(), 1);
        })
        .unwrap();
    }

    /// R02: a tid that the table knows with another start time is another task (the tid was reused). A container cannot
    /// force a pid reuse, so the old identity is made stale by hand: its start time is not the tid's, and it has no pidfd
    /// (a kernel before 6.9, where the start time is the only check). The old task ends, and the new one is born.
    #[test]
    fn a_stale_task_id_with_another_start_is_refused() {
        saman::entry(|b| {
            let tid = rustix::thread::gettid().as_raw_nonzero().get() as u32;
            let t = Tasks::default();
            let first = t.see(b, tid).expect("seen");
            let stale = TaskId {
                start: first.task.start + 1,
                ..first.task
            };
            {
                let mut g = saman::lock(&t.inner);
                let e = g.by_tid.get_mut(&tid).expect("the entry");
                e.id = stale;
                e.pidfd = None;
            }
            let again = t.see(b, tid).expect("seen again");
            assert_eq!(again.task, first.task, "the identity is read from /proc");
            assert_ne!(again.task, stale);
            assert!(
                again
                    .events
                    .iter()
                    .any(|r| matches!(r.event, Event::Gone { task } if task == stale)),
                "{:?}",
                again.events
            );
            assert!(
                again
                    .events
                    .iter()
                    .any(|r| matches!(r.event, Event::Born { task, .. } if task == first.task)),
                "{:?}",
                again.events
            );
            assert_eq!(t.len(), 1);
        })
        .unwrap();
    }

    /// The comm of a task may hold spaces and parentheses: the start time is still field 22.
    #[test]
    fn a_comm_with_parentheses_does_not_move_the_start_field() {
        let stat = "123 (a b) c) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 99999 20";
        assert_eq!(start_field(stat), Some(99999));
        assert_eq!(start_field("1 (x) S 1"), None);
    }
}
