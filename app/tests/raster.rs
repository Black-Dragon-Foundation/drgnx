//! The raster thread off the UI thread: a raster that never finishes never holds the UI thread up, and a frame
//! waiting behind a busy raster is replaced by its window's newer one. The test waits on descriptors
//! (`saman::ui::wait_readable`), as the UI thread does.

use crate::common::{Buffers, leases};
use drgnx::frame::App;
use drgnx::raster::{Compose, Composed, Painted, Raster, Scenes, Units};
use drgnx::run::Targets as _;
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerCommit, LayerId, LayerKind, LayerProps, Move};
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

/// Each frame the raster took: its scale generation, damage and moves.
type Took = Arc<Mutex<VecDeque<(u64, Vec<Rect>, Vec<Move>)>>>;

/// A raster that reports each frame it takes, then waits until the test opens its gate (or ends: a closed gate lets
/// the raster go).
struct Gated {
    took: Took,
    signal: UnixStream,
    gate: UnixStream,
}

impl Compose for Gated {
    fn compose(&mut self, _b2: &saman::Blocking, f: &Frame, _: &mut Leases) -> Painted {
        let damage: Vec<Rect> = f.layers.iter().flat_map(|l| l.damage.clone()).collect();
        let moves = f.layers.iter().flat_map(|l| l.moves.clone()).collect();
        saman::lock(&self.took).push_back((f.scale_gen, damage.clone(), moves));
        // after the test's end nobody listens
        self.signal.write_all(&[1]).unwrap_or_default();
        let mut b = [0u8; 1];
        self.gate.read(&mut b).unwrap_or_default();
        Painted {
            damage,
            work: Work::default(),
        }
    }
}

/// The test's side of a gated raster.
struct Probe {
    took: Took,
    signal: UnixStream,
    gate: UnixStream,
}

impl Probe {
    /// The next frame the raster took, waiting for it.
    fn next(&mut self) -> (u64, Vec<Rect>, Vec<Move>) {
        saman::ui::wait_readable(&[self.signal.as_fd()]).unwrap();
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
        assert_eq!(probe.next().0, 0);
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

/// The next N pictures of RASTER, shown by APP at once, in BUFFERS.
fn pictures(app: &mut App, raster: &Raster, buffers: &mut Buffers, n: usize) -> Vec<Seen> {
    let mut out = Vec::new();
    while out.len() < n {
        saman::ui::wait_readable(&[raster.wake_fd()]).unwrap();
        for pic in raster.composed() {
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
    }
    out
}

/// An app with the windows W and 8, both drawn once by the raster into BUFFERS; the picture of window 8.
fn two_windows(b: &saman::Blocking, buffers: &mut Buffers) -> (App, Raster, Seen) {
    let mut app = App::new(b).unwrap();
    let raster = Raster::start(Scenes::new(0xff20_2020)).unwrap();
    for id in [W, 8] {
        app.add_window(id, (64, 48), 120);
        app.step(configure_window(id, 1, 0)).unwrap();
    }
    drgnx::run::submit(b, &mut app, &raster, buffers);
    let mut first = pictures(&mut app, &raster, buffers, 2);
    let at = first.iter().position(|p| p.window == 8).unwrap();
    (app, raster, first.remove(at))
}

/// A picture of window W, after which the raster has done all that it was told before. Nothing of W changed.
fn picture_of_w(b: &saman::Blocking, app: &mut App, raster: &Raster, buffers: &mut Buffers) {
    app.step(configure(2)).unwrap();
    drgnx::run::submit(b, app, raster, buffers);
    let pic = pictures(app, raster, buffers, 1).remove(0);
    assert_eq!((pic.window, pic.painted.work.composed_px), (W, 0));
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
        picture_of_w(b, &mut app, &raster, &mut buffers);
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
        picture_of_w(b, &mut app, &raster, &mut buffers);
        let now = buffers.target(8, (64, 48)).expect("no target is open");
        assert!(!seen.memory.ptr_eq(&now.memory()), "it is on the screen");
        buffers.give_back(8, now);
        app.step(configure_window(8, 3, 0)).unwrap();
        drgnx::run::submit(b, &mut app, &raster, &mut buffers);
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
            let mut leases = buffers.target(W, (64, 32)).unwrap();
            let painted = scenes.compose(b2, frame, &mut leases);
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
        on_gpu.compose(b2, &quads_frame(prims.clone()), &mut g);
        on_cpu.compose(b2, &quads_frame(prims), &mut c);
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
    fn compose(&mut self, _b: &saman::Blocking, _: &Frame, _: &mut Leases) -> Painted {
        Painted {
            damage: Vec::new(),
            work: Work::default(),
        }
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

#[test]
fn a_newer_snapshot_replaces_a_queued_one() {
    let (raster, mut probe) = gated();
    let frame = |scale_gen: u64, y: i32| Frame {
        window: W,
        scale_gen,
        layers: vec![LayerCommit {
            id: LayerId(0),
            kind: LayerKind::Root,
            scene: None,
            damage: vec![Rect::new(Px(0), Px(y), Px(8), Px(1))],
            moves: Vec::new(),
            props: LayerProps::default(),
        }],
    };
    assert!(
        raster.replace(frame(0, 0)).is_err(),
        "there is nothing to replace"
    );
    // the raster is busy: the next two wait, and the second replaces the first and has its leases
    hold_up(&raster, &mut probe);
    let first = leases((8, 8));
    let memory = first.memory();
    raster.submit(frame(1, 1), first);
    assert!(raster.replace(frame(2, 2)).is_ok());
    probe.open();
    let (scale_gen, damage, _) = probe.next();
    assert_eq!(scale_gen, 2, "the newest waiting frame is composed next");
    // what the replaced frame owed is composed with it
    assert_eq!(
        damage,
        vec![
            Rect::new(Px(0), Px(2), Px(8), Px(1)),
            Rect::new(Px(0), Px(1), Px(8), Px(1))
        ]
    );
    probe.open();
    let mut answers: Vec<Composed> = Vec::new();
    while answers.len() < 2 {
        saman::ui::wait_readable(&[raster.wake_fd()]).unwrap();
        answers.extend(raster.composed());
    }
    assert_eq!((answers[1].window, answers[1].scale_gen), (W, 2));
    assert!(answers[1].leases.memory().ptr_eq(&memory));
}

/// A frame of an older scale than one before it is not painted. It is answered all the same: its buffer comes back.
#[test]
fn a_frame_that_is_dropped_gives_its_buffers_back() {
    let (raster, mut probe) = gated();
    raster.submit(moved_frame(3, BAND, 0, 0), leases((8, 40)));
    probe.next();
    let late = leases((8, 40));
    let memory = late.memory();
    raster.submit(moved_frame(2, BAND, 0, 0), late);
    probe.open();
    // for the late frame too: a raster that paints it must end, so that its answer shows the fault
    probe.open();
    let mut answers: Vec<Composed> = Vec::new();
    while answers.len() < 2 {
        saman::ui::wait_readable(&[raster.wake_fd()]).unwrap();
        answers.extend(raster.composed());
    }
    assert!(answers[0].painted.is_some());
    assert!(
        answers[1].painted.is_none(),
        "a frame of an old scale was painted"
    );
    assert!(answers[1].leases.memory().ptr_eq(&memory));
}

/// A frame of window W that moves BAND by DY rows and damages the rows from DAMAGED on, two of them.
fn moved_frame(scale_gen: u64, band: Rect, dy: i32, damaged: i32) -> Frame {
    Frame {
        window: W,
        scale_gen,
        layers: vec![LayerCommit {
            id: LayerId(1),
            kind: LayerKind::Content,
            scene: None,
            damage: vec![Rect::new(Px(0), Px(damaged), Px(8), Px(2))],
            moves: vec![Move { band, dy: Px(dy) }],
            props: LayerProps::default(),
        }],
    }
}

/// What the raster composes when A and then B wait behind a frame that it is busy with.
fn waited(a: Frame, b: Frame) -> (Vec<Rect>, Vec<Move>) {
    let (raster, mut probe) = gated();
    hold_up(&raster, &mut probe);
    raster.submit(a, leases((8, 40)));
    assert!(raster.replace(b).is_ok());
    probe.open();
    let (_, damage, moves) = probe.next();
    (damage, moves)
}

/// Whether DAMAGE holds each row of BAND from FROM to TO, whole.
fn holds_rows(damage: &[Rect], band: Rect, from: i32, to: i32) -> bool {
    (from..to).all(|y| {
        let row = Rect::new(Px(band.x), Px(y), Px(band.w), Px(1));
        damage.iter().any(|d| d.intersect(&row) == row)
    })
}

const BAND: Rect = Rect::new(Px(0), Px(4), Px(8), Px(30));

/// Two scrolls of one view that wait together are one move of the sum, and the lines that the first one owes are painted
/// where the second one takes them.
#[test]
fn two_waiting_scrolls_are_one_move() {
    let (damage, moves) = waited(moved_frame(3, BAND, -2, 32), moved_frame(3, BAND, -2, 32));
    let sum = Move {
        band: BAND,
        dy: Px(-4),
    };
    assert_eq!(moves, vec![sum]);
    assert!(holds_rows(&damage, BAND, 30, 34), "{damage:?}");
}

/// The window went to a display of another scale while a scroll waited: nothing of the old picture is moved, and all of
/// its band is painted.
#[test]
fn a_new_scale_drops_the_move() {
    let (damage, moves) = waited(moved_frame(3, BAND, -2, 32), moved_frame(4, BAND, -2, 32));
    assert_eq!(moves, Vec::new());
    assert!(holds_rows(&damage, BAND, 4, 34), "{damage:?}");
}

/// Two moves whose bands overlap and are not the same have no sum: both bands are painted.
#[test]
fn moves_of_two_bands_that_overlap_are_painted() {
    let half = Rect::new(Px(0), Px(20), Px(8), Px(18));
    let (damage, moves) = waited(moved_frame(3, BAND, -2, 32), moved_frame(3, half, 3, 20));
    assert_eq!(moves, Vec::new());
    assert!(holds_rows(&damage, BAND, 4, 38), "{damage:?}");
}
