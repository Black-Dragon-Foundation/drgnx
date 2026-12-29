//! The raster thread: it paints each window's frames off the UI thread, straight into the buffer that the compositor reads
//! ([`glitnir::pool`], [`glitnir::paint`]). It has no picture of its own: it writes pixels through the leases that come with
//! a frame, and gives them back with its answer. Each frame has one answer ([`Raster::composed`]), also one that is not
//! painted, when a newer one of its window came (latest wins), and a frame whose paint panicked. Only a closed window's
//! waiting frame has none: its buffers went with the window. The UI thread hands a frame over and goes on
//! ([`Raster::submit`] never waits on a compose), and the raster's wake descriptor turns readable for its wait when there
//! is an answer.
//!
//! A large picture is painted by the raster thread and its helpers together ([`glitnir::paint::Painters`]). One picture is
//! painted at a time, for all windows: the one that waits longest is next.
//!
//! The editor has one picture of a window on its way at a time ([`crate::frame::Flight`]), so no frame of it waits behind
//! another one of the same window.

use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerCommit, LayerId, Move};
use glitnir::paint::{By, Painters, Parts, paint};
use glitnir::plan::{Change, CostModel, Device, GpuMode, Plan, Unit};
use glitnir::pool::Leases;
use glitnir::prim::{Prim, Target, Work};
use kvardi::Px;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// The raster's answer to a frame.
#[derive(Debug)]
pub struct Composed {
    pub window: u64,
    pub scale_gen: u64,
    /// The buffers of the picture, whose target it is in now.
    pub leases: Leases,
    /// `None`: the frame was dropped, and nothing was painted.
    pub painted: Option<Painted>,
}

/// A picture that is in its target now.
#[derive(Debug, Clone)]
pub struct Painted {
    /// What differs from the picture before (all of each pane that a scroll moved is in it).
    pub damage: Vec<Rect>,
    pub work: Work,
}

/// What composes a frame: the real one fills the background and paints each layer's scene; a test may put a slow one in its
/// place.
pub trait Compose: Send + 'static {
    /// Paint FRAME into the target of LEASES, all of it: what the target lacks of the picture before comes from the source.
    /// An error is a frame that was not painted: the next one of its window is a whole one.
    fn compose(
        &mut self,
        b: &saman::Blocking,
        frame: &Frame,
        leases: &mut Leases,
    ) -> villa::Result<Painted>;
    /// How long until the compose has work without a frame (the GPU's drop after its idle time), else `None`: no
    /// timer runs while nothing is due.
    fn due(&mut self, _b: &saman::Blocking) -> Option<Duration> {
        None
    }
    /// The time `due` named has come.
    fn tick(&mut self, _b: &saman::Blocking) {}
    /// Window WINDOW is closed: nothing is kept for it.
    fn forget(&mut self, _window: u64) {}
    /// The `render.gpu` setting changed to M.
    fn set_gpu_mode(&mut self, _m: GpuMode) {}
    /// The plan's cost model came in (read from the state folder, or calibrated).
    fn set_cost_model(&mut self, _m: CostModel) {}
}

/// The render plan and the transient GPU: the raster's `Unit::Gpu` arm (docs/develop/render-plan.md).
pub struct Units {
    plan: Plan,
    gpu: logi::Gpu,
    /// Changes the GPU drew.
    gpu_rasters: u64,
}

impl Units {
    pub fn new(plan: Plan, gpu: logi::Gpu) -> Units {
        Units {
            plan,
            gpu,
            gpu_rasters: 0,
        }
    }

    /// How many changes the GPU drew.
    pub fn gpu_rasters(&self) -> u64 {
        self.gpu_rasters
    }

    /// The unit for a change of DAMAGE over LAYERS. A wake the plan asks for starts the device on the work pool; until
    /// it is ready the CPU draws.
    fn decide(&mut self, b: &saman::Blocking, layers: &[&Committed], damage: &[Rect]) -> Unit {
        let off = matches!(self.gpu.state(b), logi::State::Off { .. });
        self.plan.set_device(Device {
            awake: self.gpu.ready(b),
            available: !off,
        });
        let prims = layers
            .iter()
            .flat_map(|c| c.layers.iter().flat_map(|l| l.prims.iter()));
        let (mut count, mut glyphs) = (0u32, 0u32);
        for p in prims {
            count += 1;
            if let Prim::Text { run, .. } = p {
                glyphs += u32::try_from(run.glyphs.len()).unwrap_or(u32::MAX);
            }
        }
        let change = Change {
            layer: LayerId(0),
            props_only: false,
            damaged_px: damage.iter().map(Rect::area).sum(),
            glyphs,
            path_px: 0,
            prims: count,
            effect: None,
            animated: false,
        };
        let asked = self.plan.wakes();
        let unit = self.plan.decide(&change, FRAME);
        if self.plan.wakes() > asked {
            self.gpu.wake();
        }
        unit
    }
}

/// The frame budget the plan weighs a change against (120 Hz).
const FRAME: Duration = Duration::from_micros(8_333);

/// A layer as the last picture of its window has it.
struct Shown {
    /// Its scene, in its own coordinates.
    own: Arc<Committed>,
    pos: (Px, Px),
    /// The scene where the layer stands in the window.
    here: Arc<Committed>,
}

/// The editor's compose: the background, then each layer's committed scene, into the damage.
pub struct Scenes {
    /// The background, premultiplied ARGB.
    bg: u32,
    /// Each window's layers, kept while a frame does not change them.
    shown: BTreeMap<(u64, LayerId), Shown>,
    /// The places in each window's last picture where the mask of a glyph was missing: its next picture paints them again.
    missing: BTreeMap<u64, Vec<Rect>>,
    /// The plan and the GPU; `None`: every change on the CPU.
    units: Option<Units>,
    painters: Painters,
    /// The windows whose last picture ended in a panic: the raster thread paints the next one alone.
    panicked: BTreeSet<u64>,
}

impl Scenes {
    /// Every change on the CPU, over BG (premultiplied ARGB).
    pub fn new(bg: u32) -> Scenes {
        Scenes {
            bg,
            shown: BTreeMap::new(),
            missing: BTreeMap::new(),
            units: None,
            painters: Painters::of_machine(),
            panicked: BTreeSet::new(),
        }
    }

    /// From now on P paint the pictures.
    pub fn set_painters(&mut self, p: Painters) {
        self.painters = p;
    }

    /// Each change on the unit U's plan gives it.
    pub fn with_units(bg: u32, u: Units) -> Scenes {
        Scenes {
            units: Some(u),
            ..Scenes::new(bg)
        }
    }

    pub fn units(&self) -> Option<&Units> {
        self.units.as_ref()
    }

    /// The commit L of window WINDOW is what its layer shows from now on, and what it changes joins DAMAGE. The place that
    /// the layer left is not in it.
    fn take(&mut self, window: u64, l: &LayerCommit, damage: &mut Vec<Rect>) {
        let key = (window, l.id);
        let pos = l.props.pos;
        let old = self.shown.get(&key);
        let went = old.is_some_and(|s| s.pos != pos);
        let own = match (&l.scene, old) {
            (Some(s), _) => Some(Arc::clone(s)),
            (None, Some(s)) if went => Some(Arc::clone(&s.own)),
            _ => None,
        };
        if let Some(own) = own {
            let here = own.moved(pos);
            if went {
                damage.push(here.reach());
            }
            self.shown.insert(key, Shown { own, pos, here });
        }
        damage.extend(l.damage.iter().map(|d| d.translate(pos.0, pos.1)));
    }
}

impl Compose for Scenes {
    fn compose(
        &mut self,
        b: &saman::Blocking,
        frame: &Frame,
        leases: &mut Leases,
    ) -> villa::Result<Painted> {
        let mut damage = self.missing.remove(&frame.window).unwrap_or_default();
        // a layer that goes to another place leaves its old one, which the moves carry as well
        for l in &frame.layers {
            if let Some(s) = self.shown.get(&(frame.window, l.id))
                && s.pos != l.props.pos
            {
                damage.push(s.here.reach());
            }
        }
        // the picture moves first: the damage is in the coordinates after the moves
        let moves: Vec<Move> = frame.layers.iter().flat_map(|l| l.moves.clone()).collect();
        for m in &moves {
            m.carry(&mut damage);
        }
        for l in &frame.layers {
            self.take(frame.window, l, &mut damage);
        }
        damage.retain(|d| !d.is_empty());
        let layers: Vec<&Committed> = self
            .shown
            .range((frame.window, LayerId(0))..=(frame.window, LayerId(u32::MAX)))
            .map(|(_, s)| &*s.here)
            .collect();
        let mut canvas = leases.canvas();
        let parts = Parts::of(&canvas, &moves, &damage);
        // the picture after a panic: this thread and the CPU alone
        let alone = self.panicked.remove(&frame.window);
        let done = if !alone
            && !parts.painted.is_empty()
            && let Some(u) = &mut self.units
        {
            let t0 = stund::Instant::now();
            let unit = u.decide(b, &layers, &parts.painted);
            let mut drew = false;
            let done = if unit == Unit::Gpu {
                // the GPU draws what it can (quads); a part it refuses, or a failure, is drawn on the CPU
                let gpu = &mut u.gpu;
                let mut draw = |prims: &[Prim], t: &mut Target| {
                    let ok = gpu.raster(b, prims, t).is_ok();
                    drew |= ok;
                    ok
                };
                paint(&parts, &layers, self.bg, &mut canvas, By::Gpu(&mut draw))
            } else {
                let by = By::Painters(&self.painters);
                paint(&parts, &layers, self.bg, &mut canvas, by)
            };
            if drew {
                u.gpu_rasters += 1;
            }
            // the time counts for the unit that drew (a refused GPU change is the CPU's, which the plan does not take)
            u.plan
                .observe(if drew { Unit::Gpu } else { Unit::Cpu }, t0.elapsed());
            done
        } else {
            let one = self.painters.alone();
            let by = By::Painters(if alone { &one } else { &self.painters });
            paint(&parts, &layers, self.bg, &mut canvas, by)
        };
        let (work, missing) = match done {
            Ok(done) => done,
            // it was no matter of the threads: nothing would make the next one better
            Err(p) if alone => p.resume(),
            Err(p) => {
                self.panicked.insert(frame.window);
                return Err(villa::Error::internal(
                    "A picture of the window could not be painted.",
                )
                .with_detail(p.to_string()));
            }
        };
        if !missing.is_empty() {
            self.missing.insert(frame.window, missing);
        }
        Ok(Painted {
            damage: parts.changed,
            work,
        })
    }

    fn due(&mut self, b: &saman::Blocking) -> Option<Duration> {
        self.units.as_mut().and_then(|u| u.gpu.drop_due(b))
    }

    fn tick(&mut self, b: &saman::Blocking) {
        if let Some(u) = &mut self.units {
            u.gpu.tick(b);
        }
    }

    fn forget(&mut self, window: u64) {
        self.shown.retain(|(w, _), _| *w != window);
        self.missing.remove(&window);
        self.panicked.remove(&window);
    }

    fn set_gpu_mode(&mut self, m: GpuMode) {
        if let Some(u) = &mut self.units {
            u.plan.set_mode(m);
        }
    }

    fn set_cost_model(&mut self, m: CostModel) {
        if let Some(u) = &mut self.units {
            u.plan.set_model(m);
        }
    }
}

/// The `render.gpu` setting's value as the plan's mode: `never`, `always`, else `auto`.
pub fn gpu_mode(settings: &skipan::Settings) -> GpuMode {
    match settings.get::<String>("render.gpu").as_deref() {
        Ok("never") => GpuMode::Never,
        Ok("always") => GpuMode::Always,
        _ => GpuMode::Auto,
    }
}

/// The frames waiting for the raster, one per window, and whether the raster should stop.
#[derive(Default)]
struct Queue {
    /// The window that waits longest is first.
    waiting: VecDeque<(Frame, Leases)>,
    stop: bool,
    /// The open windows, as the UI thread said last ([`Raster::windows`]).
    windows: BTreeSet<u64>,
    /// The raster thread has not read `windows` since it changed.
    windows_new: bool,
    /// The `render.gpu` setting's new value, for the next frame's plan.
    mode: Option<GpuMode>,
    /// The cost model that came in, for the next frame's plan.
    model: Option<CostModel>,
}

/// The way back to the UI thread: the answers, and the wake that says there is one.
struct Answers {
    done: mpsc::Sender<Composed>,
    kick: UnixStream,
}

impl Answers {
    /// Answer with PIC; `false`: nobody takes answers any more.
    fn give(&self, pic: Composed) -> bool {
        let taken = saman::delivered(self.done.send(pic), "a composed picture");
        // the UI thread drains the wake before it reads the pictures; a full pipe already wakes it
        (&self.kick).write_all(&[1]).unwrap_or_default();
        taken
    }
}

/// The raster thread and its queue.
pub struct Raster {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    answers: Arc<Answers>,
    done: mpsc::Receiver<Composed>,
    wake: UnixStream,
    /// The raster thread: [`Raster::end`] ends it; a drop only reports and asks.
    thread: saman::owner::ThreadEnd,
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
        let answers = Arc::new(Answers { done: tx, kick });
        let (q, asked) = (Arc::clone(&queue), Arc::clone(&queue));
        let gives = Arc::clone(&answers);
        let thread = saman::owner::ThreadEnd::start(
            "raster",
            move || {
                let (m, cv) = &*asked;
                saman::lock(m).stop = true;
                cv.notify_one();
            },
            move |b| run(b, c, &q, &gives),
        )?;
        Ok(Raster {
            queue,
            answers,
            done,
            wake,
            thread,
        })
    }

    /// The raster thread ends and is joined: the window's close, off the UI thread's frame work. A raster that panicked
    /// has nothing left to stop.
    pub fn end(mut self) {
        let end = self.thread.end(saman::tree::WITHIN);
        if !end.is_clean() {
            tracing::warn!(%end, "the raster thread did not end cleanly");
        }
    }

    /// Hand FRAME to the raster, which paints it with LEASES. Never waits on a compose. A frame of its window that still
    /// waits is not painted, and its answer gives its buffers back; the new one has its place.
    pub fn submit(&self, frame: Frame, leases: Leases) {
        let (m, cv) = &*self.queue;
        let waited = {
            let mut q = saman::lock(m);
            let waits = q.waiting.iter_mut().find(|w| w.0.window == frame.window);
            match waits {
                Some(old) => Some(std::mem::replace(old, (frame, leases))),
                None => {
                    q.waiting.push_back((frame, leases));
                    None
                }
            }
        };
        cv.notify_one();
        if let Some((old, leases)) = waited {
            // `self` has the receiver, so the answer is taken
            self.answers.give(Composed {
                window: old.window,
                scale_gen: old.scale_gen,
                leases,
                painted: None,
            });
        }
    }

    /// The answers since the last call (never waits), oldest first.
    pub fn composed(&self) -> Vec<Composed> {
        let mut drain = [0u8; 64];
        while matches!((&self.wake).read(&mut drain), Ok(n) if n > 0) {}
        self.done.try_iter().collect()
    }

    /// The `render.gpu` setting is M from the next frame on.
    pub fn set_gpu_mode(&self, m: GpuMode) {
        let (q, _) = &*self.queue;
        saman::lock(q).mode = Some(m);
    }

    /// The open windows are NOW: the raster keeps nothing for a closed one, and paints no frame of it that waits.
    pub fn windows(&self, now: BTreeSet<u64>) {
        let (m, cv) = &*self.queue;
        let mut q = saman::lock(m);
        if q.windows != now {
            q.waiting.retain(|(f, _)| now.contains(&f.window));
            q.windows = now;
            q.windows_new = true;
            cv.notify_one();
        }
    }

    /// The plan's cost model is M from the next frame on (the first start's calibration, or the kept one, came in).
    pub fn set_cost_model(&self, m: CostModel) {
        let (q, _) = &*self.queue;
        saman::lock(q).model = Some(m);
    }

    /// Turns readable when a picture is composed.
    pub fn wake_fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }
}

/// The raster thread: take the oldest window's waiting frame, paint it, hand its leases back.
fn run(
    b: &saman::Blocking,
    mut c: impl Compose,
    queue: &(Mutex<Queue>, Condvar),
    answers: &Answers,
) {
    let mut scale_gens: BTreeMap<u64, u64> = BTreeMap::new();
    let mut windows: BTreeSet<u64> = BTreeSet::new();
    loop {
        // asked before the lock: a wake that finds nothing to do ends the wait, so this runs again
        let due = c.due(b);
        let (now, taken) = {
            let (m, cv) = queue;
            let mut q = saman::lock(m);
            loop {
                if q.stop {
                    return;
                }
                let now = std::mem::take(&mut q.windows_new).then(|| q.windows.clone());
                if let Some(next) = q.waiting.pop_front() {
                    if let Some(m) = q.mode.take() {
                        c.set_gpu_mode(m);
                    }
                    if let Some(m) = q.model.take() {
                        c.set_cost_model(m);
                    }
                    break (now, Some(next));
                }
                if now.is_some() {
                    break (now, None);
                }
                // a wait bounded only while something is due (the GPU's drop): else no timer runs
                match due {
                    Some(d) => {
                        let (g, _waited) = cv
                            .wait_timeout(q, d)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        q = g;
                        if q.waiting.is_empty() && !q.stop {
                            break (None, None);
                        }
                    }
                    None => {
                        q = cv
                            .wait(q)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                }
            }
        };
        if let Some(now) = now {
            for w in windows.difference(&now) {
                scale_gens.remove(w);
                c.forget(*w);
            }
            windows = now;
        }
        let Some((frame, mut leases)) = taken else {
            c.tick(b);
            continue;
        };
        let seen = scale_gens.entry(frame.window).or_default();
        // a frame that is not painted is answered too: its buffer goes back with the answer
        let mut painted = None;
        if !frame.is_stale(*seen) {
            *seen = frame.scale_gen;
            match c.compose(b, &frame, &mut leases) {
                Ok(p) => painted = Some(p),
                Err(e) => tracing::error!(window = frame.window, error = %e, "a picture is lost"),
            }
        }
        let pic = Composed {
            window: frame.window,
            scale_gen: frame.scale_gen,
            leases,
            painted,
        };
        if !answers.give(pic) {
            return;
        }
    }
}
