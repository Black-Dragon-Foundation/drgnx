//! A scroll moves the picture and paints only what is new (docs/develop/render-plan.md, "In the editor").
//! test-pattern: real socket (the stub hub of `erindi::stub`); the frames of the app go through the raster's own compose,
//! and each picture is compared, pixel by pixel, with one that is painted whole from the same scenes.

use drgnx::frame::App;
use drgnx::palette::Mode;
use drgnx::raster::{Compose, Composed, Raster, Scenes};
use glitnir::backing::{Backing, Backings};
use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerId, Move};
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

use crate::common;
use crate::explorer::{Wire, pool};
use crate::thumb::{file_of, views};

mod random;

/// The colour below everything. The window's own background covers it.
const BELOW: u32 = 0xff12_3456;
/// The height of a line of code, logical px.
const LINE: i32 = 21;

type Layers = BTreeMap<(u64, LayerId), Arc<Committed>>;

/// What one picture was made of.
struct Painted {
    window: u64,
    moves: Vec<Move>,
    work: Work,
}

/// The raster's side of the windows, and the judge: each picture is also painted whole.
struct Painter {
    scenes: Scenes,
    backings: Backings,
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
            backings: Backings::default(),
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
        let had = self.backings.get(id).unwrap();
        assert_eq!(had.size(), size, "{what}: the size");
        same(
            had.pixels(),
            &full,
            size.0,
            &format!("{what}: a new drawing"),
        );
        self.paint(b, &frame, size, what);
        common::shown(app, id);
        self.settle(app, b, what);
    }

    #[track_caller]
    fn paint(
        &mut self,
        b: &saman::Blocking,
        frame: &Frame,
        size: (i32, i32),
        what: &str,
    ) -> Painted {
        keep(&mut self.last, frame);
        let pic = self.scenes.compose(b, &mut self.backings, frame, size);
        let full = whole(&self.last, frame.window, size);
        same(&pic.pixels, &full, size.0, what);
        let shown = self.shown.entry(frame.window).or_default();
        if shown.len() != pic.pixels.len() {
            shown.clone_from(&pic.pixels);
        }
        for r in &pic.damage {
            for y in r.y..r.y + r.h {
                let at = (y * size.0 + r.x) as usize;
                let row = at..at + r.w as usize;
                shown[row.clone()].copy_from_slice(&pic.pixels[row]);
            }
        }
        same(shown, &pic.pixels, size.0, &format!("{what}: the damage"));
        Painted {
            window: frame.window,
            moves: frame.layers.iter().flat_map(|l| l.moves.clone()).collect(),
            work: pic.work,
        }
    }
}

/// FRAME's scenes are the last ones of its layers.
fn keep(last: &mut Layers, frame: &Frame) {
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
fn views_of(app: &mut App, id: u64) -> Vec<LpRect> {
    let mut out: Vec<_> = app
        .window_boxes(id)
        .into_iter()
        .filter(|x| x.kind == "view")
        .map(|x| x.rect)
        .collect();
    out.sort_by(|a, b| a.x.0.total_cmp(&b.x.0));
    out
}

fn pointer_at(at: (f32, f32), scale: f64, state: u32) -> PointerEv {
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

fn keys(app: &mut App, b: &saman::Blocking, id: u64, chord: &str) {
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

/// A fixed row of numbers that look random.
pub(crate) struct Dice(pub(crate) u32);

impl Dice {
    pub(crate) fn roll(&mut self, sides: u32) -> u32 {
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
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The pixels of the square of SIDE at each lower corner of the cards of window 1.
fn corners(app: &App, p: &Painter, side: i32) -> Vec<Vec<u32>> {
    let backing = p.backings.get(1).unwrap();
    let (w, _) = backing.size();
    let mut out = Vec::new();
    for card in app.cards(1) {
        let (x, y) = (card.x.0 as i32, (card.y.0 + card.h.0) as i32 - side);
        for x in [x, x + card.w.0 as i32 - side] {
            let square = (y..y + side)
                .flat_map(|y| (x..x + side).map(move |x| (y * w + x) as usize))
                .map(|i| backing.pixels()[i])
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

/// The window's buffers on a real display: the one that shows the last picture gets the damage, which holds the moved
/// pane whole; one that is older gets all. The display shows the picture each time.
#[test]
fn an_older_buffer_gets_the_full_pane() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, mut screen) = crate::perf::long_file(b, &rt, dir.path(), (1000, 700));
        let id = screen.id;
        let view = views_of(&mut app, id)[0];
        let pane = (view.w.0 as u64 - 12) * view.h.0 as u64 * 4;
        for i in 0..6 {
            app.run_id(b, id, "view.scroll-down", Value::Null);
            let work = screen.next(b, &mut app).expect("a scroll draws a picture");
            // the copy of the picture itself is 1000 x 700
            let into_buffer = work.copied_bytes - 1000 * 700 * 4;
            assert!(
                into_buffer >= pane,
                "scroll {i}: {into_buffer} bytes went into the buffer, the pane has {pane}"
            );
            let opaque = |px: &[u32]| px.iter().map(|p| p | 0xff00_0000).collect::<Vec<_>>();
            let picture = opaque(screen.backings.get(id).unwrap().pixels());
            same(
                &opaque(&screen.rec.snapshot(b)),
                &picture,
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
        backings: &mut Backings,
        frame: &Frame,
        size: (i32, i32),
    ) -> Composed {
        // after the test's end nobody listens, and a closed gate lets the raster go
        self.took.write_all(&[1]).unwrap_or_default();
        self.gate.read(&mut [0u8; 1]).unwrap_or_default();
        self.scenes.compose(b, backings, frame, size)
    }
}

/// Scrolls that wait behind a busy raster become one picture, and it is the picture of the last one.
#[test]
fn scrolls_that_wait_for_the_raster_lose_nothing() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = editor(b, &rt, dir.path());
        let (mut took, says) = UnixStream::pair().unwrap();
        let (mut open, gate) = UnixStream::pair().unwrap();
        let raster = Raster::start(Held {
            scenes: Scenes::new(BELOW),
            took: says,
            gate,
        })
        .unwrap();
        let mut last = Layers::new();
        let size = app.size_px(1).unwrap();
        app.uncommitted(1);
        let submit = |app: &mut App, last: &mut Layers| {
            let frame = app.commit(b).expect("a picture");
            keep(last, &frame);
            raster.submit(frame, size);
            common::shown(app, 1);
        };
        submit(&mut app, &mut last);
        took.read_exact(&mut [0u8; 1]).unwrap();
        // no page: its damage is most of the pane, and would hide a move that is lost
        for command in [
            "view.scroll-down",
            "view.scroll-down",
            "view.scroll-up",
            "view.scroll-down",
            "view.scroll-down",
        ] {
            run(&mut app, b, 1, command);
            submit(&mut app, &mut last);
        }
        // the first picture and then the one of all the scrolls
        let mut next = || {
            open.write_all(&[1]).unwrap();
            saman::ui::wait_readable(&[raster.wake_fd()]).unwrap();
            raster.composed().remove(0).pixels
        };
        next();
        let got = next();
        same(
            &got,
            &whole(&last, 1, size),
            size.0,
            "the scrolls that waited",
        );
        raster.end();
        drop((stub, app, rt));
    })
    .unwrap();
}
