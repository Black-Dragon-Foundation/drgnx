//! The syncer: one thread per process that writes and `fdatasync`s what the segments queue. It writes when `BATCH`
//! records are waiting, or `BATCH_WAIT` after the first one, whichever is first; when nothing is queued it blocks on
//! its queue (0 idle wakeups). An appender never waits on it: a send on an unbounded queue. A crash loses at most the
//! records of the last batch.

use std::fs::File;
use std::io::Write;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::segment::{Inner, refused};

/// Records written together.
pub const BATCH: usize = 256;
/// The longest the first record of a batch waits for company.
pub const BATCH_WAIT: Duration = Duration::from_millis(4);

/// What gives whole frames on the syncer's thread, off the thread that asks for them.
pub(crate) type Made = Box<dyn FnOnce(&saman::Blocking) -> villa::Result<Vec<u8>> + Send>;

pub(crate) enum Job {
    /// `bytes`, whole frames, to the end of the segment's file.
    Write { seg: Arc<Inner>, bytes: Vec<u8> },
    /// The frames that `made` gives, to the end of the segment's file.
    Made { seg: Arc<Inner>, made: Made },
    /// The segment's file is made, empty, and `first` is written to it. A segment that cannot be made has failed.
    Start { seg: Arc<Inner>, first: Made },
    /// Everything queued before this is on disk: answer.
    Flush { reply: Sender<()> },
    /// Nothing that is queued after this is written until a flush is asked for: for a test.
    HoldUntilFlush,
}

/// The writer thread writes nothing that is queued from here on until someone asks for a flush: for a test.
#[doc(hidden)]
pub fn hold_writes_until_flush() -> villa::Result<()> {
    queue()?
        .send(Job::HoldUntilFlush)
        .map_err(|_| villa::Error::unavailable("the log's writer thread has stopped"))
}

/// Waits until everything queued before this call, by any writer of this process, is written.
pub fn flush(b: &saman::Blocking) -> villa::Result<()> {
    let stopped = || villa::Error::unavailable("the log's writer thread has stopped");
    let (tx, rx) = std::sync::mpsc::channel();
    queue()?
        .send(Job::Flush { reply: tx })
        .map_err(|_| stopped())?;
    saman::recv(b, &rx).map_err(|_| stopped())
}

static SYNCER: OnceLock<Option<Sender<Job>>> = OnceLock::new();

/// The queue of the process's syncer thread, which starts on first use.
pub(crate) fn queue() -> villa::Result<&'static Sender<Job>> {
    let q = SYNCER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        saman::spawn_thread("skra-syncer", move |b| run(b, rx))
            .ok()
            .map(|_| tx)
    });
    q.as_ref()
        .ok_or_else(|| villa::Error::unavailable("the log's writer thread could not start"))
}

fn is_flush(j: &Job) -> bool {
    matches!(j, Job::Flush { .. })
}

fn run(b: &saman::Blocking, rx: Receiver<Job>) {
    while let Ok(first) = saman::recv(b, &rx) {
        let started = stund::real::Instant::now();
        let mut flush = is_flush(&first);
        let mut writes = usize::from(!flush);
        let mut held = matches!(first, Job::HoldUntilFlush);
        let mut batch = vec![first];
        while !flush && (held || writes < BATCH) {
            let j = if held {
                match saman::recv(b, &rx) {
                    Ok(j) => j,
                    Err(_) => break,
                }
            } else {
                let left = BATCH_WAIT.saturating_sub(started.elapsed());
                if left.is_zero() {
                    break;
                }
                match saman::recv_timeout(b, &rx, left) {
                    Ok(j) => j,
                    Err(_) => break,
                }
            };
            flush = is_flush(&j);
            held |= matches!(j, Job::HoldUntilFlush);
            writes += usize::from(!flush);
            batch.push(j);
        }
        process(b, batch);
    }
}

/// Writes the batch's records, each segment's in order, and answers each flush after the records before it.
fn process(b: &saman::Blocking, batch: Vec<Job>) {
    let mut pending: Vec<(Arc<Inner>, Vec<u8>)> = Vec::new();
    for job in batch {
        match job {
            Job::Write { seg, bytes } => {
                match pending.iter_mut().find(|(s, _)| Arc::ptr_eq(s, &seg)) {
                    Some((_, held)) => held.extend_from_slice(&bytes),
                    None => pending.push((seg, bytes)),
                }
            }
            Job::Made { seg, made } => {
                commit(b, &mut pending);
                seg.write_made(b, made);
            }
            Job::Start { seg, first } => {
                commit(b, &mut pending);
                seg.start(b, first);
            }
            Job::Flush { reply } => {
                commit(b, &mut pending);
                saman::delivered(reply.send(()), "a log flush's waiter");
            }
            Job::HoldUntilFlush => {}
        }
    }
    commit(b, &mut pending);
}

fn commit(b: &saman::Blocking, pending: &mut Vec<(Arc<Inner>, Vec<u8>)>) {
    for (seg, bytes) in pending.drain(..) {
        seg.write_out(b, &bytes);
    }
}

impl Inner {
    /// Writes `bytes` to the end of the file and makes them durable; on a failure the segment is failed for good
    /// (its appenders and `sync` say so) and nothing more is written to it.
    fn write_out(&self, b: &saman::Blocking, bytes: &[u8]) {
        let Some(file) = self.file().filter(|_| !self.is_failed()) else {
            return;
        };
        match self.put(b, file, bytes) {
            Ok(()) => self.advance_flushed(bytes.len() as u64),
            Err(e) => self.fail(&e.into()),
        }
    }

    fn put(&self, b: &saman::Blocking, mut file: &File, bytes: &[u8]) -> std::io::Result<()> {
        refused(self.path())?;
        file.write_all(bytes)?;
        eitri::sync::data(b, file)
    }

    /// Writes the frames that `made` gives. An appender gave them no place: the segment is longer by them from now on.
    fn write_made(&self, b: &saman::Blocking, made: Made) {
        let Some(file) = self.file().filter(|_| !self.is_failed()) else {
            return;
        };
        match made(b).and_then(|bytes| Ok(self.put(b, file, &bytes).map(|()| bytes.len())?)) {
            Ok(n) => self.longer(n as u64),
            Err(e) => self.fail(&e),
        }
    }

    /// Makes the segment's file and writes `first` to it. `first` runs before there is a file.
    fn start(&self, b: &saman::Blocking, first: Made) {
        let made = || -> villa::Result<(File, u64)> {
            let bytes = first(b)?;
            if let Some(dir) = self.path().parent() {
                eitri::fs::create_dir_all(b, dir)?;
            }
            let file = eitri::open_append(b, self.path(), Some(0o600))?;
            // what an earlier try left is no whole frame
            file.set_len(0)?;
            self.put(b, &file, &bytes)?;
            Ok((file, bytes.len() as u64))
        };
        match made() {
            Ok((file, n)) => self.started(file, n),
            Err(e) => self.fail(&e),
        }
    }
}
