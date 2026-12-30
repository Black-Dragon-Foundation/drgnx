//! The raster thread off the UI thread: a raster that never finishes never holds the UI thread up, each frame that it was
//! given is answered, and a window that gets no buffer says why. The test waits on descriptors ([`readable`]), as the UI
//! thread does.

use crate::common::live::readable;
use crate::common::{Buffers, leases};
use drgnx::frame::App;
use drgnx::raster::{Compose, Composed, Painted, Raster, Scenes, Units};
use drgnx::run::Targets;
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerCommit, LayerId, LayerKind, LayerProps};
use glitnir::paint::Painters;
use glitnir::pool::{Leases, Memory};
use glitnir::prim::Work;
use kvardi::Px;
use skel::event::{ConfigureEv, NHSHELL_STATE_SUSPENDED, Record, ShellEvent};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

const W: u64 = 7;

fn configure(serial: u32) -> Record {
    configure_window(W, serial, 0)
}

/// The compositor's configure of window ID, whose state bits are STATES.
fn configure_window(id: u64, serial: u32, states: u32) -> Record {
    Record::new(
        ShellEvent::Configure(ConfigureEv {
            w: 64,
            h: 48,
            states,
            serial,
        }),
        id,
        0,
    )
}

/// The scale generation of each frame that the raster took.
type Took = Arc<Mutex<VecDeque<u64>>>;

/// A raster that reports each frame it takes, then waits until the test opens its gate (or ends: a closed gate lets
/// the raster go).
struct Gated {
    took: Took,
    signal: UnixStream,
    gate: UnixStream,
}

impl Compose for Gated {
    fn compose(
        &mut self,
        _b2: &saman::Blocking,
        f: &Frame,
        _: &mut Leases,
    ) -> villa::Result<Painted> {
        saman::lock(&self.took).push_back(f.scale_gen);
        // after the test's end nobody listens
        self.signal.write_all(&[1]).unwrap_or_default();
        let mut b = [0u8; 1];
        self.gate.read(&mut b).unwrap_or_default();
        Ok(Painted {
            damage: Vec::new(),
            work: Work::default(),
        })
    }
}

/// The test's side of a gated raster.
struct Probe {
    took: Took,
    signal: UnixStream,
    gate: UnixStream,
}

impl Probe {
    /// The scale generation of the next frame that the raster took, waiting for it.
    fn next(&mut self) -> u64 {
        readable(&[self.signal.as_fd()], "a frame that the raster takes");
        let mut b = [0u8; 1];
        assert_eq!(self.signal.read(&mut b).unwrap(), 1);
        saman::lock(&self.took).pop_front().unwrap()
    }

    /// Let the raster finish the frame it holds.
    fn open(&mut self) {
        self.gate.write_all(&[1]).unwrap();
    }
}

fn gated() -> (Raster, Probe) {
    let took = Took::default();
    let (signal, heard) = UnixStream::pair().unwrap();
    let (gate, opener) = UnixStream::pair().unwrap();
    let raster = Raster::start(Gated {
        took: Arc::clone(&took),
        signal,
        gate,
    })
    .unwrap();
    (
        raster,
        Probe {
            took,
            signal: heard,
            gate: opener,
        },
    )
}

#[test]
fn the_ui_thread_never_waits_on_the_raster() {
    saman::entry(|b2| {
        let (raster, mut probe) = gated();
        // The raster holds frame 0 and its gate stays shut, so a UI step that waited on the raster would never return.
        // The watchdog opens the gate only to end such a wait, after a bound; it marks that it did, and a pass needs
        // that mark absent. A state, not a clock reading: load does not change it.
        let opened = Arc::new(AtomicBool::new(false));
        let (done, mut watch) = UnixStream::pair().unwrap();
        watch
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let watchdog = {
            let (opened, mut gate) = (Arc::clone(&opened), probe.gate.try_clone().unwrap());
            saman::spawn_thread("raster-watchdog", move |_b| {
                // a closed `done` reads end of file: the normal end, the loop returned
                if watch.read(&mut [0u8; 1]).is_err() {
                    opened.store(true, Ordering::SeqCst);
                    gate.write_all(&[1]).unwrap_or_default();
                }
            })
            .unwrap()
        };
        let mut app = App::new(b2).unwrap();
        app.add_window(W, (64, 48), 120);
        for n in 0..600u32 {
            app.step(configure(n + 1)).unwrap();
            let f = app.commit(b2).expect("a changed, shown window commits");
            raster.submit(f, leases((64, 48)));
            crate::common::shown(&mut app, W);
        }
        drop(done);
        saman::join(b2, watchdog).unwrap();
        assert!(
            !opened.load(Ordering::SeqCst),
            "a UI step waited on the raster"
        );
        // the raster took the first frame and never finished it, and took no other
        assert_eq!(probe.next(), 0);
        assert_eq!(
            saman::lock(&probe.took).len(),
            0,
            "the raster took a second frame"
        );
    })
    .unwrap();
}

/// A picture that was shown: its window, the memory of its buffer, its pixels, and what the raster said of it.
struct Seen {
    window: u64,
    memory: Weak<Memory>,
    pixels: Vec<u32>,
    painted: Painted,
}

/// The next N answers of RASTER.
fn answers(raster: &Raster, n: usize) -> Vec<Composed> {
    let mut out = Vec::new();
    while out.len() < n {
        readable(&[raster.wake_fd()], "an answer of the raster");
        out.extend(raster.composed());
    }
    assert_eq!(out.len(), n, "one answer for each frame");
    out
}

/// The next N pictures of RASTER, shown by APP at once, in BUFFERS.
fn pictures(app: &mut App, raster: &Raster, buffers: &mut Buffers, n: usize) -> Vec<Seen> {
    let mut out = Vec::new();
    for pic in answers(raster, n) {
        let painted = pic.painted.expect("it was painted");
        out.push(Seen {
            window: pic.window,
            memory: pic.leases.memory(),
            pixels: pic.leases.pixels(),
            painted: painted.clone(),
        });
        buffers.show(pic.window, pic.leases, &painted.damage);
        crate::common::shown(app, pic.window);
    }
    out
}

/// An app with the windows W and 8, which have no frame yet, and its raster.
fn unshown(b: &saman::Blocking) -> (App, Raster) {
    let mut app = App::new(b).unwrap();
    let raster = Raster::start(Scenes::new(0xff20_2020)).unwrap();
    for id in [W, 8] {
        app.add_window(id, (64, 48), 120);
        app.step(configure_window(id, 1, 0)).unwrap();
    }
    (app, raster)
}

/// [`unshown`], both windows drawn once by the raster into BUFFERS; the picture of window 8.
fn two_windows(b: &saman::Blocking, buffers: &mut Buffers) -> (App, Raster, Seen) {
    let (mut app, raster) = unshown(b);
    drgnx::run::submit(b, &mut app, &raster, buffers).unwrap();
    let mut first = pictures(&mut app, &raster, buffers, 2);
    let at = first.iter().position(|p| p.window == 8).unwrap();
    (app, raster, first.remove(at))
}

/// A picture of window W, after which the raster has done all that it was told before: how many pixels of W changed.
fn picture_of_w(b: &saman::Blocking, app: &mut App, raster: &Raster, buffers: &mut Buffers) -> u64 {
    app.step(configure(2)).unwrap();
    drgnx::run::submit(b, app, raster, buffers).unwrap();
    let pic = pictures(app, raster, buffers, 1).remove(0);
    assert_eq!(pic.window, W);
    pic.painted.work.composed_px
}

/// The window's own buffers are all the memory of its pictures: neither the raster nor the app has a hold on it.
#[test]
fn a_closed_window_gives_the_memory_of_its_picture_back() {
    saman::entry(|b| {
        let mut buffers = Buffers::default();
        let (mut app, raster, seen) = two_windows(b, &mut buffers);
        assert!(seen.memory.upgrade().is_some(), "it is on the screen");
        app.window_closed(8);
        buffers.close(8);
        assert!(seen.memory.upgrade().is_none(), "the memory is still held");
        // W is the only window now: its title row has no number any more, and then nothing changes
        assert!(picture_of_w(b, &mut app, &raster, &mut buffers) > 0);
        assert_eq!(picture_of_w(b, &mut app, &raster, &mut buffers), 0);
        raster.end();
    })
    .unwrap();
}

/// A hidden window gets no buffer and no picture, whatever changes in it; when it shows again it has the same picture.
#[test]
fn a_hidden_window_is_not_painted() {
    saman::entry(|b| {
        let mut buffers = Buffers::default();
        let (mut app, raster, seen) = two_windows(b, &mut buffers);
        app.step(configure_window(8, 2, NHSHELL_STATE_SUSPENDED))
            .unwrap();
        app.uncommitted(8);
        assert!(!app.due().contains(&8), "a hidden window has a frame");
        assert_eq!(picture_of_w(b, &mut app, &raster, &mut buffers), 0);
        let now = buffers.next(8, (64, 48));
        assert!(!seen.memory.ptr_eq(&now.memory()), "it is on the screen");
        buffers.give_back(8, now);
        app.step(configure_window(8, 3, 0)).unwrap();
        drgnx::run::submit(b, &mut app, &raster, &mut buffers).unwrap();
        let pic = pictures(&mut app, &raster, &mut buffers, 1).remove(0);
        assert_eq!(pic.window, 8);
        assert!(
            pic.pixels == seen.pixels,
            "the window shows another picture"
        );
        raster.end();
    })
    .unwrap();
}

/// Why [`Refusing`] gives no buffer.
#[derive(Clone, Copy)]
enum Refusal {
    /// Every buffer is the compositor's.
    Busy,
    /// Another reason: the memory is out.
    NoMemory,
}

/// The buffers of a window's shell that gives none while REFUSAL is there.
#[derive(Default)]
struct Refusing {
    buffers: Buffers,
    refusal: Option<Refusal>,
    /// How often a buffer was asked for.
    asked: usize,
}

impl Targets for Refusing {
    fn target(&mut self, window: u64, size: (i32, i32)) -> villa::Result<Option<Leases>> {
        self.asked += 1;
        match self.refusal {
            None => self.buffers.target(window, size),
            Some(Refusal::Busy) => Ok(None),
            Some(Refusal::NoMemory) => Err(villa::Error::internal("The test's memory is out.")),
        }
    }

    fn give_back(&mut self, window: u64, leases: Leases) {
        self.buffers.give_back(window, leases);
    }
}

/// The log lines of a thread, as one text.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<String>>);

impl tracing::Subscriber for Lines {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, e: &tracing::Event<'_>) {
        let mut line = format!("{}:", e.metadata().level());
        e.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                line.push_str(&format!(" {field}={value:?}"));
            },
        );
        saman::lock(&self.0).push_str(&format!("{line}\n"));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// What [`drgnx::run::submit`] answers, and what it says in the log.
fn submitted(
    b: &saman::Blocking,
    app: &mut App,
    raster: &Raster,
    targets: &mut Refusing,
) -> (villa::Result<()>, String) {
    let lines = Lines::default();
    let done = tracing::subscriber::with_default(lines.clone(), || {
        drgnx::run::submit(b, app, raster, targets)
    });
    let said = saman::lock(&lines.0).clone();
    (done, said)
}

/// The first frame gets no buffer, and not because the compositor has them all: nothing would bring the draw back, so the
/// editor ends with the reason. An empty window would say nothing.
#[test]
fn an_editor_whose_first_frame_gets_no_buffer_ends_with_the_reason() {
    saman::entry(|b| {
        let (mut app, raster) = unshown(b);
        let mut targets = Refusing {
            refusal: Some(Refusal::NoMemory),
            ..Refusing::default()
        };
        let (done, _) = submitted(b, &mut app, &raster, &mut targets);
        let e = done.expect_err("the editor goes on with an empty window");
        assert!(e.to_string().contains("The test's memory is out."), "{e}");
        raster.end();
    })
    .unwrap();
}

/// A window that the user can see gets no buffer for its next frame: the reason is in the log, the window is asked for
/// once (no loop), and it has its frame at a later chance.
#[test]
fn a_later_frame_that_gets_no_buffer_is_in_the_log() {
    saman::entry(|b| {
        let mut buffers = Buffers::default();
        let (mut app, raster, seen) = two_windows(b, &mut buffers);
        let mut targets = Refusing {
            buffers,
            refusal: Some(Refusal::NoMemory),
            asked: 0,
        };
        app.uncommitted(8);
        let (done, said) = submitted(b, &mut app, &raster, &mut targets);
        done.expect("the editor goes on");
        assert_eq!(targets.asked, 1, "{said}");
        let line = said
            .lines()
            .find(|l| l.starts_with("ERROR:"))
            .unwrap_or_else(|| panic!("no error in the log: {said}"));
        assert!(
            line.contains("The test's memory is out.") && line.contains("window=8"),
            "{line}"
        );
        assert!(app.due().contains(&8), "the window's change is forgotten");
        targets.refusal = None;
        let (done, said) = submitted(b, &mut app, &raster, &mut targets);
        done.unwrap();
        assert!(!said.contains("ERROR"), "{said}");
        let pic = pictures(&mut app, &raster, &mut targets.buffers, 1).remove(0);
        assert_eq!(pic.window, 8);
        assert!(pic.pixels == seen.pixels, "it shows another picture");
        raster.end();
    })
    .unwrap();
}

/// Every buffer is the compositor's: that is no failure, at the first frame and at each other one. Its release brings the
/// draw back.
#[test]
fn a_window_whose_buffers_are_all_on_the_screen_waits_in_silence() {
    saman::entry(|b| {
        let (mut app, raster) = unshown(b);
        let mut targets = Refusing::default();
        for first in [true, false] {
            targets.refusal = Some(Refusal::Busy);
            targets.asked = 0;
            let (done, said) = submitted(b, &mut app, &raster, &mut targets);
            done.expect("the editor goes on");
            assert_eq!(targets.asked, 2, "once for each window, first: {first}");
            assert!(!said.contains("ERROR") && !said.contains("WARN"), "{said}");
            targets.refusal = None;
            submitted(b, &mut app, &raster, &mut targets).0.unwrap();
            pictures(&mut app, &raster, &mut targets.buffers, 2);
            for id in [W, 8] {
                app.uncommitted(id);
            }
        }
        raster.end();
    })
    .unwrap();
}
/// A frame of window W that draws PRIMS over the whole of a 64 x 32 window.
fn quads_frame(prims: Vec<glitnir::prim::Prim>) -> Frame {
    let all = Rect::new(Px(0), Px(0), Px(64), Px(32));
    Frame {
        window: W,
        scale_gen: 0,
        layers: vec![LayerCommit {
            id: LayerId(0),
            kind: LayerKind::Root,
            scene: Some(glitnir::committed::Committed::one(all, prims)),
            damage: vec![all],
            moves: Vec::new(),
            props: LayerProps::default(),
        }],
    }
}

/// A frame says what it cost: the damage, the primitives, the masks and what the buffer had missed. Counts, no clock.
#[test]
fn a_composed_frame_counts_its_work() {
    saman::entry(|b2| {
        let theme = &mot::Theme::builtin()[0];
        let all = Rect::new(Px(0), Px(0), Px(64), Px(32));
        let prims = vec![glitnir::frames::background(1, (64, 32), theme)];
        let mut buffers = Buffers::default();
        let mut scenes = Scenes::new(0);
        let mut picture = |frame: &Frame| {
            let mut leases = buffers.next(W, (64, 32));
            let painted = scenes.compose(b2, frame, &mut leases).unwrap();
            buffers.show(W, leases, &painted.damage);
            painted.work
        };
        let first = picture(&quads_frame(prims.clone()));
        assert_eq!(first.composed_px, all.area());
        assert_eq!(first.items, 1);
        assert_eq!(first.glyphs, 0);
        assert_eq!(first.copied_bytes, 0);
        // a frame with less damage composes less, and a new buffer gets the rest from the one on the screen
        let mut part = quads_frame(prims);
        part.layers[0].damage = vec![Rect::new(Px(0), Px(0), Px(64), Px(2))];
        let next = picture(&part);
        assert_eq!(next.composed_px, 64 * 2);
        assert_eq!(next.items, 1);
        assert_eq!(next.copied_bytes, 64 * 30 * 4);
        // the first buffer again: it has all but the damage of the picture before, which is painted once more
        let last = picture(&part);
        assert_eq!((last.composed_px, last.copied_bytes), (64 * 2, 0));
    })
    .unwrap();
}

/// A layer is painted where its position says. A frame that only moves it, or that takes it away, leaves nothing of it at
/// the old place, in whichever buffer comes next.
#[test]
fn a_layer_is_painted_at_its_position_and_leaves_the_old_one() {
    saman::entry(|b2| {
        const BELOW: u32 = 0xff12_3456;
        let quad = glitnir::frames::background(1, (4, 2), &mot::Theme::builtin()[0]);
        let all = Rect::new(Px(0), Px(0), Px(64), Px(32));
        let own = glitnir::committed::Committed::one(all, vec![quad]);
        let none = glitnir::committed::Committed::one(all, Vec::new());
        let part = vec![Rect::new(Px(0), Px(0), Px(4), Px(2))];
        let float = |scene, damage, (x, y)| LayerCommit {
            id: LayerId(2),
            kind: LayerKind::Floating,
            scene,
            damage,
            moves: Vec::new(),
            props: LayerProps {
                pos: (Px(x), Px(y)),
                ..LayerProps::default()
            },
        };
        let mut buffers = Buffers::default();
        let mut scenes = Scenes::new(BELOW);
        // the pixels of the layers in the picture after a frame with the layers LAYERS
        let mut drawn = |layers: Vec<LayerCommit>| {
            let frame = Frame {
                window: W,
                scale_gen: 0,
                layers,
            };
            let mut leases = buffers.next(W, (64, 32));
            let painted = scenes.compose(b2, &frame, &mut leases).unwrap();
            let pixels = leases.pixels();
            buffers.show(W, leases, &painted.damage);
            let at = |i: usize| (i as i32 % 64, i as i32 / 64);
            (0..pixels.len())
                .filter(|i| pixels[*i] != BELOW)
                .map(at)
                .collect::<Vec<_>>()
        };
        let block = |x: i32, y: i32| {
            let row = |dy| (0..4).map(move |dx| (x + dx, y + dy));
            (0..2).flat_map(row).collect::<Vec<_>>()
        };
        let mut first = quads_frame(Vec::new()).layers;
        first.push(float(Some(own), part.clone(), (10, 5)));
        assert_eq!(drawn(first), block(10, 5));
        assert_eq!(
            drawn(vec![float(None, Vec::new(), (30, 20))]),
            block(30, 20)
        );
        assert_eq!(
            drawn(vec![float(None, Vec::new(), (32, 21))]),
            block(32, 21)
        );
        // its block went: an empty scene at the window's corner
        assert!(drawn(vec![float(Some(none), part, (0, 0))]).is_empty());
        assert!(drawn(Vec::new()).is_empty());
    })
    .unwrap();
}

/// The raster thread's `Unit::Gpu` arm (lavapipe in the check image): with `render.gpu = always` and the device awake,
/// a change is drawn on the GPU, and its pixels are the CPU's.
#[test]
fn a_gpu_unit_change_rasters_on_the_device_and_matches_the_cpu() {
    saman::entry(|b2| {
        const BG: u32 = 0xff20_2020;
        let clock = stund::Manual::default();
        let mut gpu = logi::Gpu::new(
            Arc::new(saman::Executor::new(1).unwrap()),
            Arc::new(clock.clone()),
            Arc::new(tidindi::Notices::new()),
        );
        gpu.wake();
        assert!(gpu.wait_ready(b2, Duration::from_secs(20)), "no device");
        let model = glitnir::plan::CostModel {
            a: 0.5,
            b: 400.0,
            c: 2.0,
            d: 2_000.0,
            u: 0.05,
            wake_cost: 30_000_000.0,
        };
        let mut plan = glitnir::plan::Plan::new(model, Arc::new(clock.clone()));
        plan.set_mode(glitnir::plan::GpuMode::Always);
        let prims = glitnir::plan::flash::prims(
            &[Rect::new(Px(4), Px(4), Px(40), Px(20))],
            glitnir::plan::Unit::Gpu,
            &mot::Theme::builtin()[0],
        );
        let size = (64, 32);
        let mut on_gpu = Scenes::with_units(BG, Units::new(plan, gpu));
        let mut on_cpu = Scenes::new(BG);
        let (mut g, mut c) = (leases(size), leases(size));
        on_gpu
            .compose(b2, &quads_frame(prims.clone()), &mut g)
            .unwrap();
        on_cpu.compose(b2, &quads_frame(prims), &mut c).unwrap();
        assert_eq!(
            on_gpu.units().map(Units::gpu_rasters),
            Some(1),
            "the change was not drawn on the GPU"
        );
        let off = g
            .pixels()
            .into_iter()
            .zip(c.pixels())
            .flat_map(|(a, b)| a.to_le_bytes().into_iter().zip(b.to_le_bytes()))
            .map(|(a, b)| a.abs_diff(b))
            .max();
        assert!(
            off.is_some_and(|d| d <= 2),
            "the GPU's pixels are off the CPU's by {off:?}"
        );
        // the device's drop is due after its idle time, and once it went nothing is due (no timer runs)
        assert_eq!(on_gpu.due(b2), Some(logi::IDLE_DROP));
        clock.advance(logi::IDLE_DROP);
        on_gpu.tick(b2);
        assert_eq!(
            on_gpu.due(b2),
            None,
            "the device stayed after its idle time"
        );
    })
    .unwrap();
}

/// A compose with nothing to draw whose `due` names a time N times.
struct Due {
    left: u8,
    ticks: UnixStream,
}

impl Compose for Due {
    fn compose(
        &mut self,
        _b: &saman::Blocking,
        _: &Frame,
        _: &mut Leases,
    ) -> villa::Result<Painted> {
        Ok(Painted {
            damage: Vec::new(),
            work: Work::default(),
        })
    }
    fn due(&mut self, _b: &saman::Blocking) -> Option<Duration> {
        (self.left > 0).then_some(Duration::from_millis(1))
    }
    fn tick(&mut self, _b: &saman::Blocking) {
        self.left -= 1;
        // after the test's end nobody listens
        self.ticks.write_all(&[self.left]).unwrap_or_default();
    }
}

/// The raster thread waits on what its compose says is due (the GPU's drop), with no frame, and ticks it; with
/// nothing due it waits on frames only.
#[test]
fn the_raster_ticks_its_compose_when_due() {
    let (ticks, mut heard) = UnixStream::pair().unwrap();
    heard.set_nonblocking(true).unwrap();
    let raster = Raster::start(Due { left: 2, ticks }).unwrap();
    let deadline = stund::Instant::now() + Duration::from_secs(10);
    let mut got = Vec::new();
    while got.len() < 2 {
        assert!(
            stund::Instant::now() < deadline,
            "the raster never ticked: {got:?}"
        );
        let mut b = [0u8; 2];
        match heard.read(&mut b) {
            Ok(n) => got.extend_from_slice(&b[..n]),
            Err(_) => stund::sleep_blocking(Duration::from_millis(5)),
        }
    }
    assert_eq!(got, [1, 0]);
    raster.end();
}

/// A frame of window 99, which the raster takes and holds: what comes after it waits.
fn hold_up(raster: &Raster, probe: &mut Probe) {
    let mut frame = quads_frame(Vec::new());
    frame.window = 99;
    raster.submit(frame, leases((8, 8)));
    probe.next();
}

/// A frame of window W, laid out at the scale generation SCALE_GEN.
fn frame_at(scale_gen: u64) -> Frame {
    Frame {
        scale_gen,
        ..quads_frame(Vec::new())
    }
}

/// A frame that still waits when a newer one of its window comes is not painted. It is answered all the same, and at once:
/// its buffer comes back while the raster is busy.
#[test]
fn a_frame_that_a_newer_one_replaces_gives_its_buffers_back() {
    let (raster, mut probe) = gated();
    hold_up(&raster, &mut probe);
    let first = leases((8, 8));
    let memory = first.memory();
    raster.submit(frame_at(1), first);
    raster.submit(frame_at(2), leases((8, 8)));
    let replaced = answers(&raster, 1).remove(0);
    assert_eq!((replaced.window, replaced.scale_gen), (W, 1));
    assert!(replaced.painted.is_none(), "it was painted");
    assert!(replaced.leases.memory().ptr_eq(&memory));
    probe.open();
    assert_eq!(probe.next(), 2, "the newest waiting frame is painted next");
    probe.open();
    let painted: Vec<u64> = answers(&raster, 2)
        .into_iter()
        .filter(|a| a.painted.is_some())
        .map(|a| a.window)
        .collect();
    assert_eq!(painted, [99, W]);
}

/// A frame of an older scale than one before it is not painted. It is answered all the same: its buffer comes back.
#[test]
fn a_frame_that_is_dropped_gives_its_buffers_back() {
    let (raster, mut probe) = gated();
    raster.submit(frame_at(3), leases((8, 40)));
    probe.next();
    let late = leases((8, 40));
    let memory = late.memory();
    raster.submit(frame_at(2), late);
    probe.open();
    // for the late frame too: a raster that paints it must end, so that its answer shows the fault
    probe.open();
    let answers = answers(&raster, 2);
    assert!(answers[0].painted.is_some());
    assert!(
        answers[1].painted.is_none(),
        "a frame of an old scale was painted"
    );
    assert!(answers[1].leases.memory().ptr_eq(&memory));
}

/// The windows that wait are painted in the order in which they came, whatever their numbers are. A newer frame of a window
/// that waits has the place of the older one: a window that changes all the time does not hold the others up, nor itself.
#[test]
fn the_window_that_waits_longest_is_painted_first() {
    let (raster, mut probe) = gated();
    hold_up(&raster, &mut probe);
    for (window, scale_gen) in [(9, 1), (8, 2), (W, 3), (9, 4), (8, 5)] {
        let frame = Frame {
            window,
            ..frame_at(scale_gen)
        };
        raster.submit(frame, leases((8, 8)));
    }
    let order = [(); 3].map(|()| {
        probe.open();
        probe.next()
    });
    probe.open();
    assert_eq!(order, [4, 5, 3]);
    let answers = answers(&raster, 6);
    let count = answers.iter().filter(|a| a.painted.is_some()).count();
    assert_eq!(count, 4, "three windows and the one that held them up");
}

/// Scenes whose painters are three, and the band at which one of them breaks (0: none does).
fn brittle() -> (Scenes, Arc<Mutex<usize>>) {
    let at = Arc::new(Mutex::new(0usize));
    let breaks = Arc::clone(&at);
    let mut scenes = Scenes::new(0xff20_2020);
    scenes.set_painters(Painters::exactly(3).at_band(move |_| {
        let left = {
            let mut at = saman::lock(&breaks);
            let left = *at;
            *at = left.saturating_sub(1);
            left
        };
        assert!(left != 1, "a band is broken");
    }));
    (scenes, at)
}

/// A frame whose picture has several bands when three paint it.
fn tall_frame() -> Frame {
    let theme = &mot::Theme::builtin()[0];
    quads_frame(vec![glitnir::frames::background(1, (64, 32), theme)])
}

/// A band of a picture panics: the frame is answered, its buffers come back, and the raster goes on. It paints the next
/// picture of the window alone, and the one after that with the others again.
#[test]
fn a_panic_in_a_band_ends_the_picture_and_not_the_raster() {
    let (scenes, at) = brittle();
    *saman::lock(&at) = 2;
    let raster = Raster::start(scenes).unwrap();
    let first = leases((64, 32));
    let memory = first.memory();
    raster.submit(tall_frame(), first);
    let lost = answers(&raster, 1).remove(0);
    assert!(lost.painted.is_none(), "a broken picture is shown");
    assert!(lost.leases.memory().ptr_eq(&memory));
    let mut plain = Vec::new();
    for bands in [1..=1, 2..=18] {
        raster.submit(tall_frame(), leases((64, 32)));
        let next = answers(&raster, 1).remove(0);
        let work = next.painted.expect("it is painted").work;
        assert!(bands.contains(&work.bands), "{work:?}");
        plain.push(next.leases.pixels());
    }
    assert!(plain[0] == plain[1]);
    let gap = mot::Theme::builtin()[0].colour(mot::Token::Gap).to_argb();
    assert!(plain[0].iter().all(|p| *p == gap));
    raster.end();
}

/// The picture after a panic panics too, on one thread: it is no matter of the bands, and the raster does not go on as if
/// nothing was.
#[test]
fn a_second_panic_goes_on() {
    saman::entry(|b| {
        let (mut scenes, at) = brittle();
        *saman::lock(&at) = 1;
        let mut target = leases((64, 32));
        let e = scenes.compose(b, &tall_frame(), &mut target);
        let e = e.expect_err("a band panicked");
        assert!(format!("{e:?}").contains("a band is broken"), "{e:?}");
        *saman::lock(&at) = 1;
        let again = saman::crew::caught(|| scenes.compose(b, &tall_frame(), &mut target));
        assert_eq!(
            again.err().map(|p| p.to_string()),
            Some("a band is broken".into())
        );
    })
    .unwrap();
}
