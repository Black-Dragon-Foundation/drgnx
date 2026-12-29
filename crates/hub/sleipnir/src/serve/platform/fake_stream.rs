//! The fake platform's debug adapter: the test says bytes as the adapter, hears what the runner wrote to it, and can
//! make the adapter vanish. The job-exec is connected as soon as `serve` waits.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use crate::serve::stream::{Link, Listener};

/// The adapter's side of a fake stream.
pub struct Adapter {
    say: Mutex<mpsc::Sender<Vec<u8>>>,
    heard: Mutex<mpsc::Receiver<Vec<u8>>>,
    taken: Arc<AtomicU64>,
    ended: Arc<AtomicBool>,
}

impl Adapter {
    /// The adapter writes BYTES.
    pub fn say(&self, bytes: &[u8]) {
        saman::delivered(
            saman::lock(&self.say).send(bytes.to_vec()),
            "the fake stream",
        );
    }

    /// The adapter closes its end (an empty write is the end of the stream).
    pub fn vanish(&self) {
        saman::delivered(saman::lock(&self.say).send(Vec::new()), "the fake stream");
    }

    /// What the runner wrote to the adapter and no call took yet.
    pub fn heard(&self) -> Option<Vec<u8>> {
        saman::lock(&self.heard).try_recv().ok()
    }

    /// How many bytes the runner has read from the adapter.
    pub fn taken(&self) -> u64 {
        self.taken.load(Ordering::SeqCst)
    }

    /// Whether the stream has ended on the runner's side: the link was shut, or the runner's read saw the adapter's end.
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
}

/// The runner's end.
struct FakeLink {
    from_adapter: Mutex<mpsc::Receiver<Vec<u8>>>,
    /// What an adapter's write held beyond the last read's buffer.
    rest: Mutex<Vec<u8>>,
    /// The adapter's own sender, so that a shutdown can end a read that waits (an empty write).
    wake: mpsc::Sender<Vec<u8>>,
    to_adapter: Mutex<mpsc::Sender<Vec<u8>>>,
    taken: Arc<AtomicU64>,
    ended: Arc<AtomicBool>,
}

impl Link for FakeLink {
    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut rest = saman::lock(&self.rest);
        if rest.is_empty() {
            match saman::lock(&self.from_adapter).iter().next() {
                Some(v) => *rest = v,
                None => {
                    self.ended.store(true, Ordering::SeqCst);
                    return Ok(0);
                }
            }
        }
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        rest.drain(..n);
        if n == 0 {
            self.ended.store(true, Ordering::SeqCst);
        }
        self.taken.fetch_add(n as u64, Ordering::SeqCst);
        Ok(n)
    }
    fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        saman::lock(&self.to_adapter)
            .send(bytes.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }
    fn shutdown(&self) {
        // the reader of a real link sees the end whether or not it reads at this moment
        self.ended.store(true, Ordering::SeqCst);
        saman::delivered(self.wake.send(Vec::new()), "the fake stream");
    }
}

/// The fake's listener: the job-exec is connected already.
struct FakeListener(Arc<FakeLink>);

impl Listener for FakeListener {
    fn accept(&self, _b: &saman::Blocking) -> io::Result<Arc<dyn Link>> {
        Ok(self.0.clone())
    }
    fn cancel(&self, _b: &saman::Blocking) {}
}

/// A new adapter and the listener that gives its link.
pub(super) fn adapter() -> (Arc<Adapter>, Arc<dyn Listener>) {
    let (say, from_adapter) = mpsc::channel();
    let (to_adapter, heard) = mpsc::channel();
    let taken = Arc::new(AtomicU64::new(0));
    let ended = Arc::new(AtomicBool::new(false));
    let link = Arc::new(FakeLink {
        from_adapter: Mutex::new(from_adapter),
        rest: Mutex::new(Vec::new()),
        wake: say.clone(),
        to_adapter: Mutex::new(to_adapter),
        taken: taken.clone(),
        ended: ended.clone(),
    });
    let adapter = Arc::new(Adapter {
        say: Mutex::new(say),
        heard: Mutex::new(heard),
        taken,
        ended,
    });
    (adapter, Arc::new(FakeListener(link)))
}
