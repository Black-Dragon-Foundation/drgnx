//! The raster thread: it composes each window's frames into the window's backing, off the UI thread. The UI thread
//! hands a frame over and goes on ([`Raster::submit`] never waits on a compose): a frame that waits behind a busy
//! raster is replaced by a newer one of its window, never queued behind it (latest wins). A frame laid out at an
//! older scale than one already seen for its window is dropped. Each composed picture comes back through
//! [`Raster::composed`], and the raster's wake descriptor turns readable for the UI thread's wait.

use glitnir::backing::Backings;
use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerCommit, LayerId, LayerKind, Move};
use glitnir::plan::{Change, CostModel, Device, GpuMode, Plan, Unit};
use glitnir::prim::{Prim, Target, Work};
use kvardi::Px;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// A window's picture as the raster left it: its pixels (premultiplied ARGB, rows packed), its size, the damage the
/// compose covered (all of each band that a scroll moved is in it) and what it cost.
#[derive(Debug, Clone)]
pub struct Composed {
    pub window: u64,
    pub scale_gen: u64,
    pub size: (i32, i32),
    pub pixels: Arc<Vec<u32>>,
    pub damage: Vec<Rect>,
    /// What the compose cost, its copy of the picture included. The copy into the window's buffer comes after it
    /// ([`crate::run::present`] says its bytes).
    pub work: Work,
}

/// What composes a frame: the real one fills the background and draws each layer's scene into the backing; a test
/// may put a slow one in its place.
pub trait Compose: Send + 'static {
    fn compose(
        &mut self,
        b: &saman::Blocking,
        backings: &mut Backings,
        frame: &Frame,
        size: (i32, i32),
    ) -> Composed;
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

/// The editor's compose: the background, then each layer's committed scene, into the damage.
pub struct Scenes {
    /// The background, premultiplied ARGB.
    bg: u32,
    /// Each window's layers' last scenes, kept while a frame does not change them.
    scenes: BTreeMap<(u64, LayerId), Arc<Committed>>,
    /// The plan and the GPU; `None`: every change on the CPU.
    units: Option<Units>,
}

impl Scenes {
    /// Every change on the CPU, over BG (premultiplied ARGB).
    pub fn new(bg: u32) -> Scenes {
        Scenes {
            bg,
            scenes: BTreeMap::new(),
            units: None,
        }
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
}

impl Compose for Scenes {
    fn compose(
        &mut self,
        b2: &saman::Blocking,
        backings: &mut Backings,
        frame: &Frame,
        size: (i32, i32),
    ) -> Composed {
        let b = backings.ensure(frame.window, size.0, size.1);
        // the picture moves first: the damage is in the coordinates after the moves
        let (w, h) = b.size();
        let all = Rect::new(Px(0), Px(0), Px(w), Px(h));
        let mut moved_px = 0;
        let mut bands: Vec<Rect> = Vec::new();
        for m in frame.layers.iter().flat_map(|l| &l.moves) {
            moved_px += b.scroll(m.dy, m.band);
            bands.push(m.band.intersect(&all));
        }
        for l in &frame.layers {
            if let Some(s) = &l.scene {
                self.scenes.insert((frame.window, l.id), Arc::clone(s));
            }
            for r in &l.damage {
                b.damage(*r);
            }
        }
        let damage = b.pending().to_vec();
        let layers: Vec<&Committed> = self
            .scenes
            .range((frame.window, LayerId(0))..=(frame.window, LayerId(u32::MAX)))
            .map(|(_, s)| &**s)
            .collect();
        let mut work;
        if !damage.is_empty()
            && let Some(u) = &mut self.units
        {
            let t0 = stund::Instant::now();
            let unit = u.decide(b2, &layers, &damage);
            let mut drew = false;
            if unit == Unit::Gpu {
                // the GPU draws what it can (quads); a part it refuses, or a failure, is drawn on the CPU
                let gpu = &mut u.gpu;
                let mut draw = |prims: &[Prim], t: &mut Target| {
                    let ok = gpu.raster(b2, prims, t).is_ok();
                    drew |= ok;
                    ok
                };
                work = b.compose_layers(&layers, self.bg, Some(&mut draw));
            } else {
                work = b.compose_layers(&layers, self.bg, None);
            }
            if drew {
                u.gpu_rasters += 1;
            }
            // the time counts for the unit that drew (a refused GPU change is the CPU's, which the plan does not take)
            u.plan
                .observe(if drew { Unit::Gpu } else { Unit::Cpu }, t0.elapsed());
        } else {
            work = b.compose_layers(&layers, self.bg, None);
        }
        work.moved_px += moved_px;
        let pixels = b.picture();
        work.copied_bytes += std::mem::size_of_val(pixels.as_slice()) as u64;
        // the screen has the old picture: for it, all of a moved band changed
        let mut shown = bands.clone();
        shown.extend(
            damage
                .into_iter()
                .filter(|d| !bands.iter().any(|b| b.intersect(d) == *d)),
        );
        Composed {
            window: frame.window,
            scale_gen: frame.scale_gen,
            size: b.size(),
            pixels,
            damage: shown,
            work,
        }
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
        self.scenes.retain(|(w, _), _| *w != window);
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
    waiting: BTreeMap<u64, (Frame, (i32, i32))>,
    stop: bool,
    /// The open windows and whether each one shows, as the UI thread said last ([`Raster::windows`]).
    windows: BTreeMap<u64, bool>,
    /// The raster thread has not read `windows` since it changed.
    windows_new: bool,
    /// The `render.gpu` setting's new value, for the next frame's plan.
    mode: Option<GpuMode>,
    /// The cost model that came in, for the next frame's plan.
    model: Option<CostModel>,
}

/// The raster thread and its queue.
pub struct Raster {
    queue: Arc<(Mutex<Queue>, Condvar)>,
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
        let (q, asked) = (Arc::clone(&queue), Arc::clone(&queue));
        let thread = saman::owner::ThreadEnd::start(
            "raster",
            move || {
                let (m, cv) = &*asked;
                saman::lock(m).stop = true;
                cv.notify_one();
            },
            move |b| run(b, c, &q, &tx, kick),
        )?;
        Ok(Raster {
            queue,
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

    /// The `render.gpu` setting is M from the next frame on.
    pub fn set_gpu_mode(&self, m: GpuMode) {
        let (q, _) = &*self.queue;
        saman::lock(q).mode = Some(m);
    }

    /// The open windows are NOW, and whether each one shows. The raster keeps nothing for a closed window, and no picture
    /// for a hidden one (33 MB at 4K, two times): its next frame is painted whole, from the scenes that are kept.
    pub fn windows(&self, now: BTreeMap<u64, bool>) {
        let (m, cv) = &*self.queue;
        let mut q = saman::lock(m);
        if q.windows != now {
            q.waiting.retain(|w, _| now.contains_key(w));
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

/// A newer frame replaced OLD: what OLD would have composed is composed by NEW too, and what OLD would have moved NEW
/// moves too, in one step. When the two sets of moves are not one set (another scale, bands that overlap), nothing moves
/// and the bands are painted whole.
fn carry_damage(mut old: Frame, new: &mut Frame) {
    let taken = |f: &mut Frame| -> Vec<Move> {
        let each = f.layers.iter_mut();
        each.flat_map(|l| std::mem::take(&mut l.moves)).collect()
    };
    let (before, after) = (taken(&mut old), taken(new));
    if !before.is_empty() || !after.is_empty() {
        let one = (old.scale_gen == new.scale_gen)
            .then(|| joined(&before, &after))
            .flatten();
        if one.is_some() {
            for l in &mut old.layers {
                l.damage.extend(before.iter().map(Move::exposed));
                for m in &after {
                    m.carry(&mut l.damage);
                }
            }
        }
        // the moves go with the content layer: they are the picture's, not a layer's
        let content = |l: &LayerCommit| l.kind == LayerKind::Content;
        let at = new.layers.iter().position(content).unwrap_or(0);
        if let Some(l) = new.layers.get_mut(at) {
            match one {
                Some(moves) => l.moves = moves,
                None => l.damage.extend(before.iter().chain(&after).map(|m| m.band)),
            }
        }
    }
    // by layer id: a frame's layers come and go (a floating card), so their places in the list differ
    for o in old.layers {
        match new.layers.iter_mut().find(|n| n.id == o.id) {
            Some(n) => {
                if n.scene.is_none() {
                    n.scene = o.scene;
                }
                n.damage.extend(o.damage);
            }
            None => new.layers.push(o),
        }
    }
}

/// The moves BEFORE and then AFTER as one set, in which each band moves once; `None` when two bands overlap and are not
/// the same.
fn joined(before: &[Move], after: &[Move]) -> Option<Vec<Move>> {
    let mut out = before.to_vec();
    for n in after {
        if let Some(o) = out.iter_mut().find(|o| o.band == n.band) {
            o.dy = Px(o.dy.0.saturating_add(n.dy.0));
        } else if out.iter().all(|o| o.band.intersect(&n.band).is_empty()) {
            out.push(*n);
        } else {
            return None;
        }
    }
    Some(out)
}

/// The raster thread: take the oldest window's waiting frame, compose it, hand the picture back.
fn run(
    b: &saman::Blocking,
    mut c: impl Compose,
    queue: &(Mutex<Queue>, Condvar),
    done: &mpsc::Sender<Composed>,
    mut kick: UnixStream,
) {
    let mut backings = Backings::default();
    let mut scale_gens: BTreeMap<u64, u64> = BTreeMap::new();
    let mut windows: BTreeMap<u64, bool> = BTreeMap::new();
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
                if let Some(next) = q.waiting.pop_first() {
                    if let Some(m) = q.mode.take() {
                        c.set_gpu_mode(m);
                    }
                    if let Some(m) = q.model.take() {
                        c.set_cost_model(m);
                    }
                    break (now, Some(next.1));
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
            for w in windows.keys().filter(|w| !now.contains_key(w)) {
                backings.forget(*w);
                scale_gens.remove(w);
                c.forget(*w);
            }
            for (w, _) in now.iter().filter(|(_, shows)| !**shows) {
                backings.forget(*w);
            }
            windows = now;
        }
        let Some((frame, size)) = taken else {
            c.tick(b);
            continue;
        };
        let seen = scale_gens.entry(frame.window).or_default();
        if frame.is_stale(*seen) {
            continue;
        }
        *seen = frame.scale_gen;
        let pic = c.compose(b, &mut backings, &frame, size);
        // a frame that waited while its window was hidden
        if windows.get(&frame.window) == Some(&false) {
            backings.forget(frame.window);
        }
        if !saman::delivered(done.send(pic), "a composed picture") {
            return;
        }
        // the UI thread drains the wake before it reads the pictures; a full pipe already wakes it
        kick.write_all(&[1]).unwrap_or_default();
    }
}
