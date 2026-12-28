//! A scroll moves the picture and paints only what is new (docs/develop/render-plan.md, "In the editor").
//! test-pattern: real socket (the stub hub of `erindi::stub`); the frames of the app go through the raster's own compose
//! into the buffers of a window, and each picture is compared, pixel by pixel, with one that is painted whole from the same
//! scenes.

use drgnx::frame::App;
use drgnx::palette::Mode;
use drgnx::raster::{self, Compose, Composed, Raster, Scenes};
use drgnx::run::Targets as _;
use glitnir::backing::Backing;
use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerId, Move};
use glitnir::pool::Leases;
use glitnir::prim::Work;
use kvardi::{Lp, Px, Scale};
use mynd::LpRect;
use serde_json::{Value, json};
use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, Record, ScrollEv, ShellEvent};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tidindi::Notice;

use crate::common::{self, Buffers};
use crate::explorer::{Wire, pool};
use crate::thumb::{file_of, views};

mod random;

/// The colour below everything. The window's own background covers it.
const BELOW: u32 = 0xff12_3456;
/// What stands in a target before the raster gets it. No picture has it: all of a window is opaque.
const MARK: u32 = 0x0bad_f00d;
/// The height of a line of code, logical px.
const LINE: i32 = 21;

pub(crate) type Layers = BTreeMap<(u64, LayerId), Arc<Committed>>;

/// What one picture was made of.
struct Painted {
    window: u64,
    moves: Vec<Move>,
    work: Work,
}

/// The raster's side of the windows, and the judge: each picture is also painted whole.
struct Painter {
    scenes: Scenes,
    buffers: Buffers,
    /// Each window's last picture, and its width.
    now: BTreeMap<u64, (Vec<u32>, i32)>,
    /// Each layer's last scene.
    last: Layers,
    /// For each window, a buffer that got the damage of each picture and nothing else.
    shown: BTreeMap<u64, Vec<u32>>,
}

impl Painter {
    /// The painter of WINDOWS of APP, each painted whole once.
    fn over(app: &mut App, b: &saman::Blocking, windows: &[u64]) -> Painter {
        let mut p = Painter {
            scenes: Scenes::new(BELOW),
            buffers: Buffers::default(),
            now: BTreeMap::new(),
            last: Layers::new(),
            shown: BTreeMap::new(),
        };
        for w in windows {
            app.uncommitted(*w);
        }
        assert!(!p.settle(app, b, "the first picture").is_empty());
        p
    }

    /// Paint every frame that is due now. WHAT names the step in a failure.
    #[track_caller]
    fn settle(&mut self, app: &mut App, b: &saman::Blocking, what: &str) -> Vec<Painted> {
        let mut out = Vec::new();
        while let Some(frame) = app.commit(b) {
            let size = app.size_px(frame.window).unwrap();
            out.push(self.paint(b, &frame, size, what));
            common::shown(app, frame.window);
        }
        out
    }

    /// The picture of window ID is the one that APP draws when it forgets what it drew before: no layer of it has an
    /// out-of-date scene. Nothing waits to be drawn.
    #[track_caller]
    fn is_fresh(&mut self, app: &mut App, b: &saman::Blocking, id: u64, what: &str) {
        let (frame, full) = fresh(app, b, id);
        let size = app.size_px(id).unwrap();
        let (had, w) = &self.now[&id];
        assert_eq!(*w, size.0, "{what}: the size");
        same(had, &full, size.0, &format!("{what}: a new drawing"));
        self.paint(b, &frame, size, what);
        common::shown(app, id);
        self.settle(app, b, what);
    }

    /// The picture of FRAME, in the next buffer of its window. The raster writes each pixel of the target that it says, once,
    /// and none of the source.
    #[track_caller]
    fn paint(
        &mut self,
        b: &saman::Blocking,
        frame: &Frame,
        size: (i32, i32),
        what: &str,
    ) -> Painted {
        keep(&mut self.last, frame);
        let mut leases = self.buffers.target(frame.window, size).unwrap();
        let (before, source) = (leases.pixels(), leases.source_pixels());
        leases.canvas().target.px.fill(MARK);
        let pic = self.scenes.compose(b, frame, &mut leases);
        assert!(
            leases.source_pixels() == source,
            "{what}: the source was written"
        );
        let mut written = 0;
        for (now, before) in leases.canvas().target.px.iter_mut().zip(before) {
            if *now == MARK {
                *now = before;
            } else {
                written += 1;
            }
        }
        let said = pic.work.moved_px + pic.work.copied_bytes / 4 + pic.work.composed_px;
        assert_eq!(written, said, "{what}: the pixels written, {:?}", pic.work);
        let now = leases.pixels();
        let full = whole(&self.last, frame.window, size);
        same(&now, &full, size.0, what);
        let shown = self.shown.entry(frame.window).or_default();
        if shown.len() != now.len() {
            shown.clone_from(&now);
        }
        for r in &pic.damage {
            for y in r.y..r.y + r.h {
                let at = (y * size.0 + r.x) as usize;
                let row = at..at + r.w as usize;
                shown[row.clone()].copy_from_slice(&now[row]);
            }
        }
        same(shown, &now, size.0, &format!("{what}: the damage"));
        self.buffers.show(frame.window, leases, &pic.damage);
        self.now.insert(frame.window, (now, size.0));
        Painted {
            window: frame.window,
            moves: frame.layers.iter().flat_map(|l| l.moves.clone()).collect(),
            work: pic.work,
        }
    }
}

/// FRAME's scenes are the last ones of its layers.
pub(crate) fn keep(last: &mut Layers, frame: &Frame) {
    for l in &frame.layers {
        if let Some(s) = &l.scene {
            last.insert((frame.window, l.id), Arc::clone(s));
        }
    }
}

/// The picture of window WINDOW painted whole from the scenes LAST.
fn whole(last: &Layers, window: u64, (w, h): (i32, i32)) -> Vec<u32> {
    let scenes: Vec<&Committed> = last
        .range((window, LayerId(0))..=(window, LayerId(u32::MAX)))
        .map(|(_, s)| &**s)
        .collect();
    let mut fresh = Backing::new(w, h);
    fresh.compose_layers(&scenes, BELOW, None);
    fresh.pixels().to_vec()
}

/// Window ID as APP draws it when it forgets what it drew before: the frame, and the picture of its scenes alone.
/// Nothing else waits to be drawn.
fn fresh(app: &mut App, b: &saman::Blocking, id: u64) -> (Frame, Vec<u32>) {
    app.uncommitted(id);
    let frame = app.commit(b).expect("a picture");
    assert_eq!(frame.window, id);
    let mut scenes = Layers::new();
    keep(&mut scenes, &frame);
    let full = whole(&scenes, id, app.size_px(id).unwrap());
    (frame, full)
}

/// GOT equals WANT, two pictures W px wide; WHAT names them.
#[track_caller]
fn same(got: &[u32], want: &[u32], w: i32, what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: the size");
    let mut off = Rect::default();
    let mut count = 0;
    for (i, (g, f)) in got.iter().zip(want).enumerate() {
        if g != f {
            count += 1;
            let i = i as i32;
            off = off.bounds(&Rect::new(Px(i % w), Px(i / w), Px(1), Px(1)));
        }
    }
    assert_eq!(count, 0, "{what}: pixels differ in {off:?}");
}

/// The rectangles of the files' views of window ID, left to right (logical px).
pub(crate) fn views_of(app: &mut App, id: u64) -> Vec<LpRect> {
    let mut out: Vec<_> = app
        .window_boxes(id)
        .into_iter()
        .filter(|x| x.kind == "view")
        .map(|x| x.rect)
        .collect();
    out.sort_by(|a, b| a.x.0.total_cmp(&b.x.0));
    out
}

pub(crate) fn pointer_at(at: (f32, f32), scale: f64, state: u32) -> PointerEv {
    PointerEv {
        x: kvardi::device_f64(at.0.into(), scale),
        y: kvardi::device_f64(at.1.into(), scale),
        button: 0x110,
        state,
    }
}

/// The wheel turns by NOTCHES over the point AT of window ID, whose scale is SCALE; no frame is drawn.
fn wheel(app: &mut App, b: &saman::Blocking, id: u64, at: (f32, f32), scale: f64, notches: i32) {
    let scroll = ScrollEv {
        v120y: 120 * notches,
        ..ScrollEv::default()
    };
    for ev in [
        ShellEvent::PointerMotion(pointer_at(at, scale, 0)),
        ShellEvent::Scroll(scroll),
    ] {
        app.step(Record::new(ev, id, 0)).expect("the wheel");
    }
    common::turn_only(app, b);
}

fn click(app: &mut App, b: &saman::Blocking, id: u64, at: (f32, f32), scale: f64) {
    for ev in [
        ShellEvent::PointerMotion(pointer_at(at, scale, 0)),
        ShellEvent::Button(pointer_at(at, scale, NHSHELL_BUTTON_PRESSED)),
        ShellEvent::Button(pointer_at(at, scale, 0)),
    ] {
        app.step(Record::new(ev, id, 0)).expect("the click");
    }
    common::turn_only(app, b);
}

pub(crate) fn keys(app: &mut App, b: &saman::Blocking, id: u64, chord: &str) {
    app.queue_key(id, lykill::parse_chord(chord).expect("a chord")[0]);
    common::turn_only(app, b);
}

fn run(app: &mut App, b: &saman::Blocking, id: u64, command: &str) {
    app.run_id(b, id, command, Value::Null);
    common::turn_only(app, b);
}

/// A point in the upper left part of the pane R. At scale 2 it is in the pane whether the app reads the pointer's place as
/// device px, which the shell gives, or as logical px.
fn inside(r: LpRect) -> (f32, f32) {
    (r.x.0 + 40.0, r.y.0 + 60.0)
}

/// Lines of many lengths, some of them empty.
fn text() -> String {
    (0..2000)
        .map(|i| format!("{}\n", format!("line {i} ").repeat(i * 7 % 11)))
        .collect()
}

/// An editor whose window 1 shows a long file; the file's path.
fn editor(b: &saman::Blocking, rt: &saman::Executor, dir: &Path) -> (Wire, App, PathBuf) {
    file_of(b, rt, dir, &text())
}

/// Window 2, at scale 2, shows FILE too.
fn second_window(app: &mut App, b: &saman::Blocking, file: &Path) {
    app.add_window(2, (900, 600), 240);
    common::configure(app, 2, (900, 600));
    app.pin_file_tab(2, file).unwrap();
    common::draw(app, b, 2);
    assert_eq!(views_of(app, 2).len(), 1, "window 2 shows the file");
}

#[test]
fn a_scroll_of_one_line_paints_one_line() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = editor(b, &rt, dir.path());
        let view = views(&mut app)[0];
        let mut p = Painter::over(&mut app, b, &[1]);
        // the line of the cursor leaves the view first
        for _ in 0..3 {
            run(&mut app, b, 1, "view.scroll-down");
            p.settle(&mut app, b, "a scroll before");
        }
        run(&mut app, b, 1, "view.scroll-down");
        let got = p.settle(&mut app, b, "the scroll");
        assert_eq!(got.len(), 1, "one picture");
        assert_eq!(got[0].moves.len(), 1, "one move");
        assert_eq!(got[0].moves[0].dy, Px(-LINE));
        // the new line, the strip of the scroll bar, and the round corners
        let (w, h) = (view.w.0 as u64, view.h.0 as u64);
        let most = w * LINE as u64 + 12 * h + 4 * 16 * (16 + LINE as u64);
        let painted = got[0].work.composed_px;
        assert!(
            painted <= most,
            "{painted} pixels were painted, not {most} at most; the view is {}",
            w * h
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

/// At 4K, with buffers of each age: the raster writes what moved, what the buffer owes and what it paints, each pixel once,
/// and nothing else, there or in the source ([`Painter::paint`] counts them).
#[test]
fn the_raster_writes_only_into_the_target() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = editor(b, &rt, dir.path());
        common::configure(&mut app, 1, (3840, 2160));
        let mut p = Painter::over(&mut app, b, &[1]);
        let mut last = Vec::new();
        for step in 0..3 {
            for command in ["view.scroll-down", "view.scroll-down", "down", "up"] {
                match command {
                    "down" | "up" => keys(&mut app, b, 1, command),
                    scroll => run(&mut app, b, 1, scroll),
                }
                last = p.settle(&mut app, b, &format!("{command}, {step}"));
            }
        }
        // the youngest free buffer is taken, so the third one waits and gets old
        let ages = &p.buffers.ages;
        assert!(ages.contains(&2) && ages.iter().any(|a| *a > 2), "{ages:?}");
        let work = last
            .last()
            .expect("a step of the cursor draws a picture")
            .work;
        assert!(
            work.composed_px + work.copied_bytes / 4 < 3840 * 2160 / 20,
            "{work:?}"
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The user pulls the window's edge, and each new size comes while a picture is painted: every picture that is painted is
/// shown, in the size that it was painted for.
#[test]
fn a_window_that_is_pulled_shows_each_picture() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, mut screen) = crate::perf::long_file(b, &rt, dir.path(), (1000, 700));
        let id = screen.id;
        let before = screen.rec.buffer_commits(b).len();
        screen.pull(b, &mut app, (980, 690));
        let mut painted = Vec::new();
        for i in 1..=8 {
            let (frame, mut leases) = screen
                .begin(b, &mut app)
                .expect("a picture of the new size");
            keep(&mut screen.last, &frame);
            let size = leases.size();
            screen.pull(b, &mut app, (980 - 20 * i, 690 - 10 * i));
            let pic = screen.paint(b, &frame, &mut leases);
            assert_ne!(
                app.size_px(id),
                Some(size),
                "the size came during the paint"
            );
            let what = format!("pull {i}");
            same(
                &leases.pixels(),
                &whole(&screen.last, id, size),
                size.0,
                &what,
            );
            let shown = screen.show(&mut app, &frame, leases, pic);
            screen.vblank(b, &mut app, shown);
            painted.push(size);
        }
        let commits: Vec<(i32, i32)> = screen.rec.buffer_commits(b)[before..]
            .iter()
            .map(|c| {
                let side = |name| c["buffer"][name].as_i64().unwrap() as i32;
                (side("w"), side("h"))
            })
            .collect();
        assert_eq!(commits, painted);
        screen.close();
        drop((stub, app, rt));
    })
    .unwrap();
}

/// A fixed row of numbers that look random.
struct Dice(u32);

impl Dice {
    fn roll(&mut self, sides: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 16) % sides
    }
}

/// Random scrolls, cursor steps, selections, notices and the palette, over two panes and two windows of two scales: each
/// picture equals one that is painted whole.
#[test]
fn a_moved_picture_equals_a_full_picture() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = editor(b, &rt, dir.path());
        app.split_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        second_window(&mut app, b, &file);
        let mut p = Painter::over(&mut app, b, &[1, 2]);
        let mut dice = Dice(7);
        let mut moves = 0;
        for step in 0..70 {
            if step == 35 {
                app.settings()
                    .set_override(b, "ui.theme", json!("high-contrast"), None, "test")
                    .unwrap();
                app.poll_settings().unwrap();
                p.settle(&mut app, b, "high contrast");
            }
            let id = 1 + u64::from(dice.roll(3) == 0);
            let scale = id as f64;
            let what = match dice.roll(12) {
                0 | 1 => "view.scroll-down",
                2 => "view.scroll-up",
                3 => "view.page-down",
                4 => "view.page-up",
                5 | 6 => "the wheel",
                7 => "down",
                8 => "shift+down",
                9 => "a click",
                10 => "a notice",
                _ => "the palette",
            };
            let panes = views_of(&mut app, id);
            let pane = panes[dice.roll(panes.len() as u32) as usize];
            match what {
                "the wheel" => {
                    let notches = [-2, -1, 1, 2, 3][dice.roll(5) as usize];
                    wheel(&mut app, b, id, inside(pane), scale, notches);
                }
                "a click" => click(&mut app, b, id, inside(pane), scale),
                "down" | "shift+down" => keys(&mut app, b, id, what),
                "a notice" => {
                    app.notices().post(Notice {
                        source: "test".into(),
                        title: format!("Notice {step}"),
                        text: "It stands over the text.".into(),
                        ..Notice::default()
                    });
                }
                "the palette" => {
                    if app.palette_boxes(id).is_empty() {
                        app.palette_open(id, Mode::Commands);
                    } else {
                        keys(&mut app, b, id, "escape");
                    }
                }
                command => run(&mut app, b, id, command),
            }
            let what = format!("step {step}, window {id}, {what}");
            for painted in p.settle(&mut app, b, &what) {
                moves += painted.moves.len();
            }
        }
        assert!(moves > 20, "only {moves} moves: the test shows too little");
        let ages = &p.buffers.ages;
        assert!(ages.contains(&2) && ages.contains(&3), "{ages:?}");
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The pixels of the square of SIDE at each lower corner of the cards of window 1.
fn corners(app: &App, p: &Painter, side: i32) -> Vec<Vec<u32>> {
    let (picture, w) = &p.now[&1];
    let mut out = Vec::new();
    for card in app.cards(1) {
        let (x, y) = (card.x.0 as i32, (card.y.0 + card.h.0) as i32 - side);
        for x in [x, x + card.w.0 as i32 - side] {
            let square = (y..y + side)
                .flat_map(|y| (x..x + side).map(move |x| (y * w + x) as usize))
                .map(|i| picture[i])
                .collect();
            out.push(square);
        }
    }
    out
}

/// The card's lower corners are where they were after a scroll, and the picture round them too.
#[test]
fn the_round_corners_stay() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = editor(b, &rt, dir.path());
        let mut p = Painter::over(&mut app, b, &[1]);
        // the thumb is not at the end, so it is in no corner
        let before = corners(&app, &p, 4);
        assert!(!before.is_empty());
        for command in ["view.scroll-down", "view.scroll-down", "view.scroll-up"] {
            run(&mut app, b, 1, command);
            p.settle(&mut app, b, command);
            assert!(
                before == corners(&app, &p, 4),
                "a corner went with the text"
            );
        }
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The window's buffers on a real display: each one gets the moved pane whole, whatever it showed before. The display shows
/// the picture each time.
#[test]
fn an_older_buffer_gets_the_full_pane() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, mut screen) = crate::perf::long_file(b, &rt, dir.path(), (1000, 700));
        let id = screen.id;
        let view = views_of(&mut app, id)[0];
        let pane = (view.w.0 as u64 - 12) * view.h.0 as u64;
        for i in 0..6 {
            app.run_id(b, id, "view.scroll-down", Value::Null);
            let work = screen.next(b, &mut app).expect("a scroll draws a picture");
            let written = work.moved_px + work.composed_px;
            assert!(
                written >= pane,
                "scroll {i}: {written} pixels went into the buffer, the pane has {pane}"
            );
            let opaque = |px: &[u32]| px.iter().map(|p| p | 0xff00_0000).collect::<Vec<_>>();
            same(
                &opaque(&screen.rec.snapshot(b)),
                &opaque(&whole(&screen.last, id, (1000, 700))),
                1000,
                &format!("scroll {i} on the display"),
            );
        }
        screen.close();
        drop((stub, app, rt));
    })
    .unwrap();
}

/// A scroll moves the picture of its own pane in its own window, and no other window has a frame.
#[test]
fn a_scroll_moves_one_pane_of_one_window() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = editor(b, &rt, dir.path());
        app.split_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        second_window(&mut app, b, &file);
        let mut p = Painter::over(&mut app, b, &[1, 2]);
        for (id, scale, nth) in [(1, 1.0, 0), (2, 2.0, 0), (1, 1.0, 1)] {
            let pane = views_of(&mut app, id)[nth];
            let rows = app.window_rows(id);
            wheel(&mut app, b, id, inside(pane), scale, 1);
            let got = p.settle(&mut app, b, &format!("window {id}, pane {nth}"));
            let now = app.window_rows(id);
            assert_eq!(
                got.len(),
                1,
                "window {id}, pane {nth} at {pane:?}: {rows:?} is now {now:?}"
            );
            assert_eq!(got[0].window, id);
            let [Move { band, .. }] = got[0].moves[..] else {
                panic!("not one move: {:?}", got[0].moves);
            };
            let s = Scale {
                output: scale as f32,
                ..Scale::default()
            };
            let (left, right) = (pane.x.to_px(&s), Lp(pane.x.0 + pane.w.0).to_px(&s));
            assert!(
                band.x >= left.0 && band.x + band.w <= right.0,
                "{band:?} is not in the pane {pane:?}"
            );
        }
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The real compose, which says that it took a frame and then waits for the test.
struct Held {
    scenes: Scenes,
    took: UnixStream,
    gate: UnixStream,
}

impl Compose for Held {
    fn compose(
        &mut self,
        b: &saman::Blocking,
        frame: &Frame,
        leases: &mut Leases,
    ) -> raster::Painted {
        // after the test's end nobody listens, and a closed gate lets the raster go
        self.took.write_all(&[1]).unwrap_or_default();
        self.gate.read(&mut [0u8; 1]).unwrap_or_default();
        self.scenes.compose(b, frame, leases)
    }
}

/// A raster that the test holds up, and the buffers of its pictures.
struct Busy {
    raster: Raster,
    took: UnixStream,
    open: UnixStream,
    buffers: Buffers,
}

impl Busy {
    fn start() -> Busy {
        let (took, says) = UnixStream::pair().unwrap();
        let (open, gate) = UnixStream::pair().unwrap();
        let raster = Raster::start(Held {
            scenes: Scenes::new(BELOW),
            took: says,
            gate,
        })
        .unwrap();
        Busy {
            raster,
            took,
            open,
            buffers: Buffers::default(),
        }
    }

    /// The raster takes a frame of a window that no test looks at, and holds it: what comes now waits.
    fn block(&mut self) {
        let frame = Frame {
            window: 99,
            scale_gen: 0,
            layers: Vec::new(),
        };
        self.raster.submit(frame, common::leases((8, 8)));
        self.took.read_exact(&mut [0u8; 1]).unwrap();
    }

    /// FRAME of SIZE goes to the raster; REPLACES: in the place of the one that waits.
    fn send(&mut self, frame: Frame, size: (i32, i32), replaces: bool) {
        if replaces {
            assert!(self.raster.replace(frame).is_ok(), "no frame waited");
        } else {
            let leases = self.buffers.target(frame.window, size).unwrap();
            self.raster.submit(frame, leases);
        }
    }

    /// The raster goes on: the picture that it paints next.
    fn next(&mut self) -> Composed {
        self.open.write_all(&[1]).unwrap();
        saman::ui::wait_readable(&[self.raster.wake_fd()]).unwrap();
        self.raster.composed().remove(0)
    }

    /// The raster paints the frame that it has next, which is shown: its pixels.
    fn shown(&mut self) -> Vec<u32> {
        self.took.read_exact(&mut [0u8; 1]).unwrap();
        let pic = self.next();
        let pixels = pic.leases.pixels();
        let painted = pic.painted.expect("it was painted");
        self.buffers.show(pic.window, pic.leases, &painted.damage);
        pixels
    }
}

/// Scrolls that wait behind a busy raster become one picture, and it is the picture of the last one.
#[test]
fn scrolls_that_wait_for_the_raster_lose_nothing() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = editor(b, &rt, dir.path());
        let mut busy = Busy::start();
        let mut last = Layers::new();
        let size = app.size_px(1).unwrap();
        app.uncommitted(1);
        let mut submit = |app: &mut App, busy: &mut Busy, replaces| {
            let frame = app.commit(b).expect("a picture");
            keep(&mut last, &frame);
            busy.send(frame, size, replaces);
            common::shown(app, 1);
        };
        submit(&mut app, &mut busy, false);
        busy.shown();
        busy.block();
        // no page: its damage is most of the pane, and would hide a move that is lost
        for (i, command) in [
            "view.scroll-down",
            "view.scroll-down",
            "view.scroll-up",
            "view.scroll-down",
            "view.scroll-down",
        ]
        .into_iter()
        .enumerate()
        {
            run(&mut app, b, 1, command);
            submit(&mut app, &mut busy, i > 0);
        }
        // the frame that was in the way, and then the one of all the scrolls
        assert_eq!(busy.next().window, 99);
        same(
            &busy.shown(),
            &whole(&last, 1, size),
            size.0,
            "the scrolls that waited",
        );
        busy.raster.end();
        drop((stub, app, rt));
    })
    .unwrap();
}
