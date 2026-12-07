//! The raster thread: it composes each window's frames into the window's backing, off the UI thread. The UI thread
//! hands a frame over and goes on ([`Raster::submit`] never waits on a compose): a frame that waits behind a busy
//! raster is replaced by a newer one of its window, never queued behind it (latest wins). A frame laid out at an
//! older scale than one already seen for its window is dropped. Each composed picture comes back through
//! [`Raster::composed`], and the raster's wake descriptor turns readable for the UI thread's wait.

use glitnir::backing::Backings;
use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::Frame;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};

/// A window's picture as the raster left it: its pixels (premultiplied ARGB, rows packed), its size and the damage
/// the compose covered.
#[derive(Debug, Clone)]
pub struct Composed {
    pub window: u64,
    pub scale_gen: u64,
    pub size: (i32, i32),
    pub pixels: Arc<Vec<u32>>,
    pub damage: Vec<Rect>,
}

/// What composes a frame: the real one fills the background and draws each layer's scene into the backing; a test
/// may put a slow one in its place.
pub trait Compose: Send + 'static {
    fn compose(&mut self, backings: &mut Backings, frame: &Frame, size: (i32, i32)) -> Composed;
}

/// The editor's compose: the background, then each layer's committed scene, into the damage.
pub struct Scenes {
    /// The background, premultiplied ARGB.
    pub bg: u32,
    /// Each window's last scene, kept while a frame does not change it.
    pub scenes: BTreeMap<u64, Arc<Committed>>,
}

impl Compose for Scenes {
    fn compose(&mut self, backings: &mut Backings, frame: &Frame, size: (i32, i32)) -> Composed {
        let b = backings.ensure(frame.window, size.0, size.1);
        for l in &frame.layers {
            if let Some(s) = &l.scene {
                self.scenes.insert(frame.window, Arc::clone(s));
            }
            for r in &l.damage {
                b.damage(*r);
            }
        }
        let damage = b.pending().to_vec();
        b.compose(self.scenes.get(&frame.window).map(|s| &**s), self.bg);
        Composed {
            window: frame.window,
            scale_gen: frame.scale_gen,
            size: b.size(),
            pixels: Arc::new(b.pixels().to_vec()),
            damage,
        }
    }
}

/// The frames waiting for the raster, one per window, and whether the raster should stop.
#[derive(Default)]
struct Queue {
    waiting: BTreeMap<u64, (Frame, (i32, i32))>,
    stop: bool,
}

/// The raster thread and its queue.
pub struct Raster {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    done: mpsc::Receiver<Composed>,
    wake: UnixStream,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Raster {
    /// A raster thread named `raster`, composing with C.
    pub fn start(c: impl Compose) -> villa::Result<Raster> {
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let (tx, done) = mpsc::channel();
        let (wake, kick) = UnixStream::pair()
            .map_err(|e| villa::Error::io("The raster's wake could not be made.").with_source(e))?;
        // neither end ever waits: a full pipe already wakes the UI thread
        for end in [&wake, &kick] {
            end.set_nonblocking(true).map_err(|e| {
                villa::Error::io("The raster's wake could not be made.").with_source(e)
            })?;
        }
        let q = Arc::clone(&queue);
        let thread = saman::spawn_thread("raster", move || run(c, &q, &tx, kick))?;
        Ok(Raster {
            queue,
            done,
            wake,
            thread: Some(thread),
        })
    }

    /// Hand FRAME (its window `size` device pixels) to the raster; a frame of its window still waiting is replaced.
    /// Never waits on a compose.
    pub fn submit(&self, frame: Frame, size: (i32, i32)) {
        let (m, cv) = &*self.queue;
        let mut q = saman::lock(m);
        // the replaced frame's damage stays owed: the newer frame takes it over (a frame damages only what changed)
        let replaced = q.waiting.insert(frame.window, (frame, size));
        if let Some((old, _)) = replaced
            && let Some((new, _)) = q.waiting.get_mut(&old.window)
        {
            carry_damage(old, new);
        }
        cv.notify_one();
    }

    /// The pictures composed since the last call (never waits), each window's newest only.
    pub fn composed(&self) -> Vec<Composed> {
        let mut drain = [0u8; 64];
        while matches!((&self.wake).read(&mut drain), Ok(n) if n > 0) {}
        let mut out: BTreeMap<u64, Composed> = BTreeMap::new();
        while let Ok(c) = self.done.try_recv() {
            out.insert(c.window, c);
        }
        out.into_values().collect()
    }

    /// Turns readable when a picture is composed.
    pub fn wake_fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }
}

/// A newer frame replaced OLD: what OLD would have composed is composed by NEW too.
fn carry_damage(old: Frame, new: &mut Frame) {
    for (o, n) in old.layers.into_iter().zip(new.layers.iter_mut()) {
        if n.scene.is_none() {
            n.scene = o.scene;
        }
        n.damage.extend(o.damage);
    }
}

impl Drop for Raster {
    fn drop(&mut self) {
        let (m, cv) = &*self.queue;
        saman::lock(m).stop = true;
        cv.notify_one();
        if let Some(t) = self.thread.take() {
            // a raster that panicked has nothing left to stop
            t.join().unwrap_or_default();
        }
    }
}

/// The raster thread: take the oldest window's waiting frame, compose it, hand the picture back.
fn run(
    mut c: impl Compose,
    queue: &(Mutex<Queue>, Condvar),
    done: &mpsc::Sender<Composed>,
    mut kick: UnixStream,
) {
    let mut backings = Backings::default();
    let mut scale_gens: BTreeMap<u64, u64> = BTreeMap::new();
    loop {
        let (frame, size) = {
            let (m, cv) = queue;
            let mut q = saman::lock(m);
            loop {
                if q.stop {
                    return;
                }
                if let Some(next) = q.waiting.pop_first() {
                    break next.1;
                }
                q = cv
                    .wait(q)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        };
        let seen = scale_gens.entry(frame.window).or_default();
        if frame.is_stale(*seen) {
            continue;
        }
        *seen = frame.scale_gen;
        let pic = c.compose(&mut backings, &frame, size);
        if !saman::delivered(done.send(pic), "a composed picture") {
            return;
        }
        // the UI thread drains the wake before it reads the pictures; a full pipe already wakes it
        kick.write_all(&[1]).unwrap_or_default();
    }
}
