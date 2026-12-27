//! The log of a job's last attempt, put aside before the job is given out again. A job that goes back to the queue has its
//! `log` renamed to `log.<attempt>` on the queue's file thread, which may stand behind other file work (a read of a slow
//! disk). No machine gets the job before that rename has ended, so the next attempt never writes into the log of the last
//! one. The end of the rename is an event that places the jobs again: no time is waited for. Meanwhile the job is in the
//! queue with its reason ([`WaitReason::LogAside`]), and it can be stopped.
//!
//! State: one mark per job, written by the owner's thread only and never stored. A restarted hub puts the log of each queued
//! job aside again ([`Queue::logs_aside`]), before it gives any job out.

use super::super::link;
use super::*;

/// The jobs whose last log is not aside yet, each with the mark of its rename. The end of a rename takes only its own mark: a
/// state that was built again ignores the ends that the old one asked for.
#[derive(Default)]
pub(super) struct LogsAside {
    open: BTreeMap<String, Arc<()>>,
}

impl LogsAside {
    /// Whether the last log of JOB is not aside yet.
    fn waits(&self, job: &str) -> bool {
        self.open.contains_key(job)
    }

    /// The rename with MARK of JOB's log has ended.
    fn ended(&mut self, job: &str, mark: &Arc<()>) {
        if self.open.get(job).is_some_and(|m| Arc::ptr_eq(m, mark)) {
            self.open.remove(job);
        }
    }
}

impl Queue {
    /// Job ID's `log` is attempt ATTEMPT's, which ran its last: it becomes `log.<attempt>`, with its times, so the next
    /// attempt's log starts empty. The job is given out only after that. An attempt that wrote nothing has no log, and a
    /// second call finds none. With a rename under way there is nothing to add: no attempt came since.
    pub(super) fn keep_log(&self, st: &mut Core, id: &str, attempt: u32) {
        if st.logs_aside.waits(id) {
            return;
        }
        let mark = Arc::new(());
        st.logs_aside.open.insert(id.to_string(), mark.clone());
        let dir = self.exec_root.join(id);
        let work = move |b: &saman::Blocking| {
            let (log, kept) = (dir.join("log"), dir.join(format!("log.{attempt}")));
            let times = (link::times_file(&log), link::times_file(&kept));
            for (from, to) in [times, (log, kept)] {
                match eitri::fs::rename(b, &from, &to) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        tracing::warn!("runners: {} is not kept: {e}", to.display());
                    }
                    _ => {}
                }
            }
        };
        let id = id.to_string();
        Self::file_effect(
            st,
            "a requeued attempt's log kept",
            work,
            Some(Box::new(
                move |_: &saman::Blocking, _: &Queue, st: &mut Core, ()| {
                    st.logs_aside.ended(&id, &mark);
                    st.ask_place();
                    vec![]
                },
            )),
        );
    }

    /// At a restart: the last hub may have stopped between the write that sent a job back and the rename of its log. The log
    /// of each queued job that had an attempt is put aside; one that is aside already is not there.
    pub(super) fn logs_aside(&self, st: &mut Core) {
        for j in st.store.live_arcs() {
            if j.phase.queued() && j.attempt > 0 {
                self.keep_log(st, &j.id, j.attempt);
            }
        }
    }

    /// Whether job ID waits at NOW until the log of its last attempt is aside. Its reason is written once, not at each pass.
    pub(super) fn log_not_aside(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        now: u64,
        out: &mut Vec<Outcome>,
    ) -> bool {
        if !st.logs_aside.waits(id) {
            return false;
        }
        let each = vec![refusal(LOCAL, WaitReason::LogAside, Class::Transient, None)];
        let said = st.job(id).is_some_and(|j| {
            matches!(&j.phase, Phase::Ready { why: Why::Machines(was), .. }
                if was.iter().any(|r| matches!(r.reason, WaitReason::LogAside)))
        });
        if !said {
            let fx = st.apply(id, jb::Event::Waits(Why::Machines(each)), now);
            self.carry(b, st, fx, None, now, out);
        }
        true
    }
}
