//! The queue's file work (hub supervisor design, "S3b-2 stage 2", "File IO as messages"): the renames of a job's log, the
//! end of a redacted log, a late result's file, the rows read back from a requeued attempt's log. The owner never touches
//! a file: each piece of file work is an effect gated on the ack of the batch that holds the transition that caused it
//! ([`super::gate`]), and runs on one thread of the queue's own, `queue-files`, in the order the owner decided it (the
//! pieces of one log must be written in order, which a pool does not keep). The thread is the owner's servant: it does
//! the IO and decides nothing. Work whose result the owner decides from comes back as [`Msg::FileDone`]: a second
//! transition, whose outcomes are the owner's own, in that turn's output. What the job layer gets goes through the same
//! thread, after the file work decided before it, so the job layer never reads a file the hub has not written yet.

use super::*;

/// One piece of file work, with the file thread's token (it runs there, never on the caller's thread).
pub(crate) type Work = Box<dyn FnOnce(&saman::Blocking) + Send>;

/// What takes a piece of file work's result R on the owner: the transition that needed it, and the outcomes it gives the
/// job layer (in that turn's output, after the ack of the batch that holds the transition). It gets the owner thread's
/// token.
pub(crate) type Then<R> =
    Box<dyn FnOnce(&saman::Blocking, &Queue, &mut Core, R) -> Vec<Outcome> + Send>;

/// [`Then`] with its result bound: what [`Msg::FileDone`] runs on the owner, with the owner thread's token.
pub(crate) type Done = Box<dyn FnOnce(&saman::Blocking, &Queue, &mut Core) -> Vec<Outcome> + Send>;

/// What puts job J's returned data BACK (its patch applied or kept with a card, its outputs unpacked), run on the file
/// thread: the job layer's, [`Queue::on_returned`].
pub(crate) type Returner =
    Arc<dyn Fn(&saman::Blocking, &crate::runners::job::Job, returned::Back) + Send + Sync>;

/// The thread that does the queue's file work, in order.
pub(crate) struct Files {
    /// None once the queue's stop closed it.
    tx: Mutex<Option<std::sync::mpsc::Sender<Work>>>,
    /// The thread, until the queue's stop joins it ([`Files::stop`]).
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Files {
    /// The thread NAME, reading the clock its maker reads (`saman::spawn_thread` carries it).
    pub(crate) fn start(name: &'static str) -> villa::Result<Files> {
        let (tx, rx) = std::sync::mpsc::channel::<Work>();
        let thread = saman::spawn_thread(name, move |b| {
            while let Ok(w) = saman::recv(b, &rx) {
                w(b);
            }
        })?;
        Ok(Files {
            tx: Mutex::new(Some(tx)),
            thread: Mutex::new(Some(thread)),
        })
    }

    /// W runs after every piece of work sent before it.
    pub(crate) fn run(&self, w: Work) {
        let sent = saman::lock(&self.tx).as_ref().map(|tx| tx.send(w));
        if !matches!(sent, Some(Ok(()))) {
            tracing::warn!("runners: the queue's file thread has ended: a file effect is dropped");
        }
    }

    /// The thread ends after the work sent before this call, and is joined: no file work is lost, and no thread stays.
    /// False when it ended in a panic.
    pub(crate) fn stop(&self, b: &saman::Blocking) -> bool {
        saman::lock(&self.tx).take();
        let Some(thread) = saman::lock(&self.thread).take() else {
            return true;
        };
        saman::join(b, thread).is_ok()
    }
}

impl Queue {
    /// F puts a runner's returned data back: a job that has some is not ended in the store until F has run for it
    /// (`ended_there`), so no reader sees its end before its patch and its outputs are in place.
    pub fn on_returned(&self, f: Returner) {
        *saman::lock(&self.returner) = Some(f);
    }

    /// WORK, file work WHAT, runs on the queue's file thread after the ack of the batch this turn ends with. THEN, when
    /// given, takes its result on the owner (`Msg::FileDone`): the transition that needs the file's answer. WORK gets the
    /// file thread's token.
    pub(super) fn file_effect<R: Send + 'static>(
        st: &mut Core,
        what: &'static str,
        work: impl FnOnce(&saman::Blocking) -> R + Send + 'static,
        then: Option<Then<R>>,
    ) {
        Self::effect_on(st, |q| &q.files, what, work, then);
    }

    /// [`Queue::file_effect`] on the queue's disk thread, `queue-disk`: the hub's disk sources pass, whose listing of a slow
    /// disk may stand still for long. It holds no file work and no output of the queue (those go in order on
    /// `queue-files`); passes run one after the other.
    pub(super) fn disk_effect<R: Send + 'static>(
        st: &mut Core,
        what: &'static str,
        work: impl FnOnce(&saman::Blocking) -> R + Send + 'static,
        then: Option<Then<R>>,
    ) {
        Self::effect_on(st, |q| &q.disk, what, work, then);
    }

    /// WORK on the thread that ON picks, after the ack of the batch this turn ends with; THEN takes its result on the owner.
    fn effect_on<R: Send + 'static>(
        st: &mut Core,
        on: fn(&Queue) -> &Files,
        what: &'static str,
        work: impl FnOnce(&saman::Blocking) -> R + Send + 'static,
        then: Option<Then<R>>,
    ) {
        st.gate.push(Box::new(move |_, q, _| {
            let mail = q.mail.clone();
            on(q).run(Box::new(move |b| {
                let r = work(b);
                if let Some(then) = then {
                    mail.tell(Msg::FileDone {
                        what,
                        then: Box::new(move |b: &saman::Blocking, q: &Queue, st: &mut Core| {
                            then(b, q, st, r)
                        }),
                    });
                }
            }));
        }));
    }
}
