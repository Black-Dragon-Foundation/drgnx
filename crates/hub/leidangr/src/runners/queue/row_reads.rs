//! The logs that are being read before their jobs go back to the queue. An attempt that ended with no verdict gave rows: its
//! job is requeued only after the hub read them from its log, so the next attempt runs the rest only
//! ([`Queue::requeued_with_rows`]). The read is on the queue's file thread; until it ends, or its time is over, the job
//! stays on its runner in the store while its attempt is already `requeued` in the protocol, so no second attempt starts.
//! A job that is stopped meanwhile ends cancelled at the end of its read. After a restart it has no read, and the wait of a
//! stop (`stop_wait_s`) ends it.
//!
//! State: one [`RowRead`] per job, written by the owner's thread only and never stored. A restarted hub finds the job
//! detached with no open attempt and reads the log again ([`Queue::end_unheld`]).

use super::*;

/// How long a job waits for the rows of its lost attempt, seconds. The read of a log takes milliseconds.
// timer: peer-may-vanish (a disk that is dead ends no read, so no event says that the rows will never come)
pub(super) const READ_WAIT_S: u64 = 30;

/// One job's read: which attempt's log, by which suite it is judged, and why the job goes back.
pub(super) struct RowRead {
    /// Which read this is: the result of an earlier one is not its answer.
    no: u64,
    until: u64,
    pub(super) attempt: u32,
    pub(super) suite: Suite,
    pub(super) why: jb::Requeue,
}

impl RowRead {
    /// The read of an attempt that never ran: it has no log, so nothing is waited for.
    pub(super) fn of_no_log(attempt: u32, suite: Suite, why: jb::Requeue) -> RowRead {
        RowRead {
            no: 0,
            until: 0,
            attempt,
            suite,
            why,
        }
    }
}

/// The reads that a job waits for, by job.
#[derive(Default)]
pub(super) struct RowReads {
    last: u64,
    open: BTreeMap<String, RowRead>,
}

impl RowReads {
    /// Whether JOB waits for a read.
    pub(super) fn reads(&self, job: &str) -> bool {
        self.open.contains_key(job)
    }

    /// When the wait of each read is over.
    pub(super) fn deadlines(&self) -> impl Iterator<Item = u64> + '_ {
        self.open.values().map(|r| r.until)
    }

    /// Read NO of JOB, taken as answered; none when its time was over, or a newer read took its place.
    fn answered(&mut self, job: &str, no: u64) -> Option<RowRead> {
        if self.open.get(job)?.no != no {
            return None;
        }
        self.open.remove(job)
    }

    /// The reads whose time is over at NOW, taken as given up.
    fn given_up(&mut self, now: u64) -> Vec<(String, RowRead)> {
        let over: Vec<String> = self
            .open
            .iter()
            .filter(|(_, r)| r.until <= now)
            .map(|(job, _)| job.clone())
            .collect();
        over.into_iter()
            .filter_map(|job| self.open.remove_entry(&job))
            .collect()
    }
}

impl Queue {
    /// JOB, whose rows SUITE reads, goes back to the queue for WHY once the log of its attempt ATTEMPT is read: two
    /// transitions, the log read on the file thread, the rows and the requeue decided on the owner.
    pub(super) fn requeue_after_read(
        &self,
        st: &mut Core,
        job: String,
        attempt: u32,
        suite: Suite,
        why: jb::Requeue,
        now: u64,
    ) {
        let log = self.exec_root.join(&job).join("log");
        st.row_reads.last += 1;
        let no = st.row_reads.last;
        let read = RowRead {
            no,
            until: now.saturating_add(READ_WAIT_S),
            attempt,
            suite,
            why,
        };
        st.row_reads.open.insert(job.clone(), read);
        Self::file_effect(
            st,
            "a requeued attempt's rows",
            move |b| {
                let mut log = eitri::fs::read(b, &log).unwrap_or_default();
                // a line that the loss cut is no result
                log.truncate(log.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1));
                log
            },
            Some(Box::new(
                move |b: &saman::Blocking, q: &Queue, st: &mut Core, log: Vec<u8>| {
                    let Some(read) = st.row_reads.answered(&job, no) else {
                        return vec![];
                    };
                    let now = crate::clock::wall_secs() as u64;
                    q.requeued_with_rows(b, st, &job, &read, &log, now)
                },
            )),
        );
    }

    /// The jobs whose log was not read in time at NOW go back to the queue with no rows of it: all its rows run again.
    pub(super) fn give_up_reads(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        for (job, read) in st.row_reads.given_up(now) {
            tracing::warn!(
                "runners: job {job}: the log of attempt {} was not read in {READ_WAIT_S} s; its rows run again",
                read.attempt
            );
            out.append(&mut self.requeued_with_rows(b, st, &job, &read, &[], now));
        }
    }

    /// The jobs that the store has detached and whose attempt nothing will end: the attempt protocol does not hold it open,
    /// and its log is not being read. None at the end of a turn; after a restart the hub's stop may have left some.
    pub(super) fn unheld(st: &Core) -> Vec<Arc<QJob>> {
        st.store
            .live_arcs()
            .into_iter()
            .filter(|j| matches!(j.phase, Phase::Detached { .. }) && !st.row_reads.reads(&j.id))
            .filter(|j| {
                !st.attempts
                    .attempt(&j.id, j.attempt)
                    .is_some_and(|a| a.state.open())
            })
            .collect()
    }

    /// At a restart: each unheld job ([`Queue::unheld`]) gets the end that the protocol gives an attempt of a lost runner,
    /// at once. The hub stopped between the write of the job and the write of its attempt (no row), while it read the
    /// log (`requeued`), or before the job's own end was written (`lost`, `finished`). A `requeued` attempt sends its job back
    /// whatever the job is: that was decided before the stop (a refused offer never ran).
    pub(super) fn end_unheld(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let effects = Self::unheld(st)
            .into_iter()
            .map(|j| {
                let decided = st
                    .attempts
                    .attempt(&j.id, j.attempt)
                    .is_some_and(|a| a.state == attempts::AttemptState::Requeued);
                let job = j.id.clone();
                if decided || j.spec.restartable {
                    let reason = attempts::RUNNER_LOST.to_string();
                    Effect::Requeue { job, reason }
                } else {
                    Effect::Lost { job }
                }
            })
            .collect();
        self.apply(b, st, effects, now, out);
    }
}
