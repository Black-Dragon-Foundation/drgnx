//! The queue's file work (hub supervisor design, "S3b-2 stage 2", "File IO as messages"): the renames of a job's log, the
//! end of a redacted log, a late result's file, the rows read back from a requeued attempt's log. The owner never touches
//! a file: each piece of file work is an effect gated on the ack of the batch that holds the transition that caused it
//! ([`super::gate`]), and runs on one thread of the queue's own, `queue-files`, in the order the owner decided it (the
//! pieces of one log must be written in order, which a pool does not keep). The thread is the owner's servant: it does
//! the IO and decides nothing. Work whose result the owner decides from comes back as [`Msg::FileDone`]: a second
//! transition, whose outcomes are the owner's own, in that turn's output. What the job layer gets goes through the same
//! thread, after the file work decided before it, so the job layer never reads a file the hub has not written yet.

use super::*;

/// One piece of file work.
pub(crate) type Work = Box<dyn FnOnce() + Send>;

/// What takes a piece of file work's result R on the owner: the transition that needed it, and the outcomes it gives the
/// job layer (in that turn's output, after the ack of the batch that holds the transition).
pub(crate) type Then<R> = Box<dyn FnOnce(&Queue, &mut Core, R) -> Vec<Outcome> + Send>;

/// [`Then`] with its result bound: what [`Msg::FileDone`] runs on the owner.
pub(crate) type Done = Box<dyn FnOnce(&Queue, &mut Core) -> Vec<Outcome> + Send>;

/// The thread that does the queue's file work, in order.
pub(crate) struct Files {
    tx: Mutex<std::sync::mpsc::Sender<Work>>,
}

impl Files {
    /// The thread, reading the clock its maker reads.
    pub(crate) fn start() -> villa::Result<Files> {
        let (tx, rx) = std::sync::mpsc::channel::<Work>();
        let clock = saman::owner::inherit_clock();
        // the thread ends when the queue (the sender) goes: nobody joins it
        saman::spawn_thread("queue-files", move |_b| {
            clock();
            while let Ok(w) = rx.recv() {
                w();
            }
        })?;
        Ok(Files { tx: Mutex::new(tx) })
    }

    /// W runs after every piece of work sent before it.
    pub(crate) fn run(&self, w: Work) {
        if saman::lock(&self.tx).send(w).is_err() {
            tracing::warn!("runners: the queue's file thread has ended: a file effect is dropped");
        }
    }
}

impl Queue {
    /// WORK, file work WHAT, runs on the queue's file thread after the ack of the batch this turn ends with. THEN, when
    /// given, takes its result on the owner (`Msg::FileDone`): the transition that needs the file's answer.
    pub(super) fn file_effect<R: Send + 'static>(
        st: &mut Core,
        what: &'static str,
        work: impl FnOnce() -> R + Send + 'static,
        then: Option<Then<R>>,
    ) {
        // before the restore the owner holds the answer: only a hand-fed test can get here, and its door refuses the turn
        if then.is_some() && !st.restored {
            st.answer_held = true;
        }
        st.gate.push(Box::new(move |q, _| {
            let mail = q.mail.clone();
            q.files.run(Box::new(move || {
                let r = work();
                if let Some(then) = then {
                    mail.tell(Msg::FileDone {
                        what,
                        then: Box::new(move |q: &Queue, st: &mut Core| then(q, st, r)),
                    });
                }
            }));
        }));
    }
}
