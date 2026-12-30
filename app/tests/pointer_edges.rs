//! The item under the pointer is the item that is painted there, at any scale that a compositor can give (in 120ths),
//! with a zoom and in a window of any size (docs/develop/ui.md, "The window, its frames and the pointer"). Each check
//! puts the pointer on the first or the last painted device px of an item, at a fraction of that px.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, the pointer
//! comes in as records through `App::step`, and what is painted is read from the frames that the app draws.

use std::panic::{AssertUnwindSafe, catch_unwind};

use drgnx::frame::App;
use glitnir::geom::Rect;
use glitnir::prim::Prim;
use kvardi::{Lp, Scale};
use skel::event::{Record, ScaleEv, ScrollEv, ShellEvent};

use crate::common;
use crate::cursor::copy;
use crate::explorer::pool;
use crate::moved::Dice;
use crate::thumb::{button, file_of, motion, numbered_lines, press_at, views};

/// Scales that are not a plain fraction, and the ends of the range; random ones follow.
const NAMED: [u32; 9] = [121, 132, 160, 200, 210, 223, 270, 360, 480];
const RANDOM: usize = 27;

/// One window: its output scale times 120, the steps of its zoom, its size in logical px, and the seed of its checks,
/// which a failure says with the rest.
#[derive(Clone, Copy, Debug)]
struct Case {
    scale120: u32,
    zoom: u32,
    size: (i32, i32),
    seed: u32,
}

fn cases(dice: &mut Dice) -> Vec<Case> {
    let random: Vec<u32> = (0..RANDOM).map(|_| 120 + dice.roll(361)).collect();
    NAMED
        .into_iter()
        .chain(random)
        .zip(100..)
        .map(|(scale120, seed)| Case {
            scale120,
            zoom: dice.roll(3),
            size: (1301 + dice.roll(400) as i32, 801 + dice.roll(200) as i32),
            seed,
        })
        .collect()
}

fn apply(app: &mut App, b: &saman::Blocking, c: Case) {
    let ev = ShellEvent::Scale(ScaleEv {
        scale120: c.scale120,
    });
    app.step(Record::new(ev, 1, 0)).expect("the scale");
    app.command(b, 1, "zoom.window-reset").expect("the zoom");
    for _ in 0..c.zoom {
        app.command(b, 1, "zoom.window-in").expect("the zoom");
    }
    common::configure(app, 1, c.size);
    common::draw(app, b, 1);
}

/// What a test reads and does in one case.
struct Rig<'a> {
    app: &'a mut App,
    b: &'a saman::Blocking,
    dice: Dice,
    case: Case,
}

impl Rig<'_> {
    fn scale(&self) -> Scale {
        self.app.displays().scale(1).expect("window 1")
    }

    /// LEN logical px of the documents in device px.
    fn px(&self, len: f32) -> i32 {
        Lp(len).to_px(&self.scale()).0
    }

    /// A place inside the device px (X, Y).
    fn inside(&mut self, (x, y): (i32, i32)) -> (f32, f32) {
        let part = [0.0, 0.5, 0.99][self.dice.roll(3) as usize];
        (x as f32 + part, y as f32 + part)
    }

    fn move_to(&mut self, p: (i32, i32)) {
        let at = self.inside(p);
        motion(self.app, 1, at);
        common::draw(self.app, self.b, 1);
    }

    fn click(&mut self, p: (i32, i32)) {
        let at = self.inside(p);
        press_at(self.app, 1, at);
        button(self.app, 1, at, false);
        common::turn_only(self.app, self.b);
        common::draw(self.app, self.b, 1);
    }

    fn drag(&mut self, from: (i32, i32), to: (i32, i32)) {
        let (from, to) = (self.inside(from), self.inside(to));
        press_at(self.app, 1, from);
        motion(self.app, 1, to);
        button(self.app, 1, to, false);
        common::turn_only(self.app, self.b);
        common::draw(self.app, self.b, 1);
    }

    fn wheel(&mut self, p: (i32, i32), notches: i32) {
        self.move_to(p);
        let ev = ShellEvent::Scroll(ScrollEv {
            v120y: 120 * notches,
            ..ScrollEv::default()
        });
        self.app.step(Record::new(ev, 1, 0)).expect("the wheel");
        common::draw(self.app, self.b, 1);
    }

    /// The quads of the frame that the window draws now.
    fn quads(&mut self) -> Vec<(Rect, u32)> {
        self.app.uncommitted(1);
        let mut out = Vec::new();
        while let Some(frame) = self.app.commit(self.b) {
            for prim in frame
                .layers
                .iter()
                .filter_map(|c| c.scene.as_ref())
                .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter()))
            {
                if let Prim::Quad { rect, fill, .. } = prim {
                    out.push((*rect, *fill));
                }
            }
            common::shown(self.app, frame.window);
        }
        out
    }

    /// The painted rectangles of the two views, left and right.
    fn views(&mut self) -> [Rect; 2] {
        let s = self.scale();
        let v = views(self.app);
        assert_eq!(v.len(), 2, "{:?}", self.case);
        [v[0].to_px(&s), v[1].to_px(&s)]
    }

    /// The first line of each view.
    fn tops(&mut self) -> (String, String) {
        let rows = self.app.window_rows(1);
        (rows[0].clone(), rows[rows.len() / 2].clone())
    }

    fn top(&mut self) {
        for v in self.views() {
            self.wheel((v.x + v.w / 2, v.y + v.h / 2), -100_000);
        }
    }

    /// The line of the cursor, as the status bar says it.
    fn line(&mut self) -> usize {
        let text = self.app.window_text(1);
        let said = text.split("Ln ").nth(1).expect("a cursor");
        said.split(',')
            .next()
            .and_then(|n| n.parse().ok())
            .expect("a line")
    }

    /// The painted surface of the cursor's line in the left view.
    fn current_line(&mut self) -> Rect {
        let view = self.views()[0];
        let (high, wide) = (self.px(21.0), view.w - self.px(12.0) - 1);
        self.quads()
            .into_iter()
            .map(|(r, _)| r)
            .find(|r| r.x == view.x && r.w >= wide && (r.h - high).abs() <= 2)
            .unwrap_or_else(|| panic!("{:?}: no current line", self.case))
    }

    /// A click on the first or the last px of a row puts the cursor on the row that is painted there, and a selection
    /// ends on it.
    fn rows(&mut self) {
        self.top();
        let view = self.views()[0];
        let x = view.x + view.w / 2;
        self.click((x, view.y + 3));
        let first = self.current_line();
        for _ in 0..3 {
            let row = 1 + self.dice.roll(8) as i32;
            let y = first.y + row * first.h - self.dice.roll(2) as i32;
            let want = ((y - first.y) / first.h) as usize + 1;
            self.click((x, y));
            assert_eq!(self.line(), want, "{:?}: a click at y {y}", self.case);
            let painted = self.current_line();
            assert!(
                painted.y <= y && y < painted.y + painted.h,
                "{:?}: {y} is not in {painted:?}",
                self.case
            );
            let end = view.x + view.w - self.px(12.0) - 2;
            // past the 2 px that the divider beside the view reaches over its edge
            self.drag((view.x + self.px(4.0), first.y + 1), (end, y));
            let got = copy(self.app, self.b).concat();
            assert_eq!(
                got.matches('\n').count() + 1,
                want,
                "{:?}: a selection that ends at y {y}: {got:?}",
                self.case
            );
        }
    }

    /// The wheel on the edge columns and rows of a view moves that view, and one px past them it does not.
    fn wheel_edges(&mut self) {
        let [l, r] = self.views();
        let mid = l.y + l.h / 2;
        let checks = [
            ((l.x + l.w - 1, mid), (true, false)),
            ((l.x + l.w, mid), (false, false)),
            ((r.x, mid), (false, true)),
            ((r.x - 1, mid), (false, false)),
            ((l.x + 9, l.y), (true, false)),
            ((l.x + 9, l.y - 1), (false, false)),
        ];
        for (p, (left, right)) in checks {
            self.top();
            let was = self.tops();
            self.wheel(p, 1);
            let now = self.tops();
            assert_eq!(
                (now.0 != was.0, now.1 != was.1),
                (left, right),
                "{:?}: the wheel at {p:?}, views {l:?} {r:?}",
                self.case
            );
        }
    }

    /// The painted thumb of the scroll bar of VIEW.
    fn painted_thumb(&mut self, view: Rect) -> Rect {
        let (right, inset) = (view.x + view.w, self.px(3.0));
        self.quads()
            .into_iter()
            .map(|(r, _)| r)
            .find(|r| r.x + r.w + inset == right && r.y >= view.y && r.h >= inset * 4)
            .unwrap_or_else(|| panic!("{:?}: no thumb", self.case))
    }

    /// The lines that one notch moves, by the setting.
    fn per_notch(&self) -> i32 {
        let lines: i64 = self.app.settings().get("ui.scroll.wheel-lines").unwrap();
        i32::try_from(lines).unwrap()
    }

    /// A press on any px of the painted thumb, a move sideways and the release keep the top line, at random lines of a
    /// file of LINES lines, also when the press is made again. What moved.
    fn sideways(&mut self, lines: u32) -> Vec<String> {
        let view = views(self.app)[0].to_px(&self.scale());
        let mid = (view.x + view.w / 2, view.y + view.h / 2);
        let mut moved = Vec::new();
        for _ in 0..4 {
            self.wheel(mid, -100_000);
            let notches = 1 + self.dice.roll(lines - 90) as i32 / self.per_notch();
            self.wheel(mid, notches);
            let thumb = self.painted_thumb(view);
            for _ in 0..3 {
                let was = self.app.window_rows(1)[0].clone();
                let on = (
                    thumb.x + self.dice.roll(thumb.w as u32) as i32,
                    thumb.y + self.dice.roll(thumb.h as u32) as i32,
                );
                let at = self.inside(on);
                press_at(self.app, 1, at);
                let aside = (at.0 - 30.0 - self.dice.roll(200) as f32, at.1);
                motion(self.app, 1, aside);
                button(self.app, 1, aside, false);
                common::turn_only(self.app, self.b);
                common::draw(self.app, self.b, 1);
                let now = self.app.window_rows(1)[0].clone();
                if now != was {
                    moved.push(format!(
                        "{:?}, {lines} lines: a press at {on:?} on the thumb {thumb:?}: {was} then {now}",
                        self.case
                    ));
                }
            }
        }
        moved
    }

    /// A press on the first or the last px of the painted thumb holds it; a press beside it moves it there.
    fn thumb(&mut self) {
        self.top();
        let view = self.views()[0];
        let mid = (view.x + view.w / 2, view.y + view.h / 2);
        let (right, strip) = (view.x + view.w, self.px(12.0));
        for edge in 0..6 {
            self.top();
            // 600 to 1200 lines down: the thumb is clear of both ends
            let notches = 3 * (200 + self.dice.roll(200) as i32) / self.per_notch();
            self.wheel(mid, notches);
            let thumb = self.painted_thumb(view);
            let (x, held) = match edge {
                0 => ((thumb.x, thumb.y), true),
                1 => ((thumb.x, thumb.y + thumb.h - 1), true),
                2 => ((thumb.x, thumb.y - 2), false),
                3 => ((thumb.x, thumb.y + thumb.h + 1), false),
                4 => ((right - strip + 1, thumb.y - 40), false),
                _ => ((right - strip - 2, thumb.y - 40), true),
            };
            let was = self.tops();
            let at = self.inside(x);
            press_at(self.app, 1, at);
            common::draw(self.app, self.b, 1);
            let now = self.tops();
            assert_eq!(
                now.0 == was.0,
                held,
                "{:?}: edge {edge}: a press at {x:?} by the thumb {thumb:?}: {was:?} {now:?}",
                self.case
            );
            button(self.app, 1, at, false);
            common::draw(self.app, self.b, 1);
        }
    }

    /// The gap between two painted cards takes a drag of the divider, on its first and its last px.
    fn divider(&mut self) {
        let s = self.scale();
        let cards = self.app.cards(1);
        let (left, next) = (cards[0].to_px(&s), cards[1].to_px(&s));
        let (end, mid) = (left.x + left.w, left.y + left.h / 2);
        for (x, resizes) in [
            (end, true),
            (next.x - 1, true),
            (end - self.px(12.0), false),
        ] {
            let before = self.app.cards(1);
            let was = before[0].w.0;
            let by = self.px(40.0);
            self.drag((x, mid), (x + by, mid));
            let now = self.app.cards(1)[0].w.0;
            // the card's edge comes to the pointer, from wherever in the gap the drag started
            let want = was + (x + by - end) as f32 / s.effective();
            assert_eq!(
                (now - want).abs() <= 3.0,
                resizes,
                "{:?}: a drag from x {x}, the card ends at {end}: {was} then {now}; {before:?} then {:?}",
                self.case,
                self.app.cards(1)
            );
            if resizes {
                // the edge comes back to where it was, so that no case leaves another width for the next
                self.drag((x + by, mid), (end, mid));
            }
        }
    }

    /// The painted tabs of the files TITLES, left to right: the drawn rows that hold their names.
    fn painted_tabs(&mut self, titles: [&str; 2]) -> Vec<Rect> {
        let s = self.scale();
        let boxes = self.app.window_boxes(1);
        let tab_of = |name: &mynd::BoxFact| {
            std::iter::successors(name.parent, |p| boxes.iter().find(|y| y.id == *p)?.parent)
                .filter_map(|p| boxes.iter().find(|y| y.id == p))
                .find(|y| y.kind == "row" && y.rect.h.0 == 30.0)
                .map(|y| y.rect.to_px(&s))
        };
        let mut tabs: Vec<Rect> = boxes
            .iter()
            .filter(|x| x.kind == "text" && titles.contains(&x.text.as_str()))
            .filter_map(tab_of)
            .collect();
        tabs.sort_by_key(|r| r.x);
        tabs
    }

    /// A tab takes the hover and the click on its first px, and the px before it takes neither.
    fn tabs(&mut self) {
        let titles = ["long.txt", "other.txt"];
        // the tab that shows has its file's icon and is wider, so the tabs are read with the first one shown
        let was = self.painted_tabs(titles);
        assert_eq!(was.len(), 2, "{:?}: two tabs: {was:?}", self.case);
        self.click((was[0].x, was[0].y + was[0].h / 2));
        let tabs = self.painted_tabs(titles);
        assert!(
            tabs.len() == 2 && tabs[0].y == tabs[1].y && tabs[0].x + tabs[0].w < tabs[1].x,
            "{:?}: two tabs side by side: {tabs:?}",
            self.case
        );
        let y = tabs[0].y + tabs[0].h / 2;
        let (first, second) = ((tabs[0].x, y), (tabs[1].x, y));
        let gap = (tabs[1].x - 1, y);
        let shows_first = self.tops();
        for (p, over) in [(second, true), (gap, false)] {
            self.move_to((1, 1));
            let was = self.quads();
            self.move_to(p);
            let new: Vec<Rect> = self
                .quads()
                .into_iter()
                .filter(|q| !was.contains(q))
                .map(|q| q.0)
                .collect();
            let there = new
                .iter()
                .any(|r| r.x <= p.0 && p.0 < r.x + r.w && r.y <= p.1 && p.1 < r.y + r.h);
            assert_eq!(there, over, "{:?}: a hover at {p:?}: {new:?}", self.case);
        }
        // the px before the second tab takes no click, its first px does, and the first tab brings its file back
        for (p, changes) in [(gap, false), (second, true), (first, false)] {
            self.click(p);
            let shows = self.tops();
            assert_eq!(
                shows != shows_first,
                changes,
                "{:?}: a click at {p:?}: {shows_first:?} then {shows:?}",
                self.case
            );
        }
    }
}

/// One check of a case and its name.
type Check = (&'static str, fn(&mut Rig<'_>));

const CHECKS: [Check; 5] = [
    ("rows", |r| r.rows()),
    ("wheel", |r| r.wheel_edges()),
    ("thumb", |r| r.thumb()),
    ("divider", |r| r.divider()),
    ("tabs", |r| r.tabs()),
];

#[test]
fn the_item_under_the_pointer_is_the_one_that_is_painted_there() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        for name in ["other", "third"] {
            let next = file.with_file_name(format!("{name}.txt"));
            let text: String = (0..2000).map(|i| format!("{name} {i}\n")).collect();
            eitri::fs::write(b, &next, &text).unwrap();
            app.pin_file_tab(1, &next).unwrap();
            crate::pane::read_done(b, &rt, &mut app, &next);
        }
        // the tab that shows moves to the right, and the left group keeps two tabs
        app.split_file_tab(1, &file.with_file_name("third.txt"))
            .unwrap();
        common::draw(&mut app, b, 1);
        crate::pointer_scale::on_a_display(&mut app, 1);
        let mut dice = Dice(7);
        let mut failed = Vec::new();
        for case in cases(&mut dice) {
            apply(&mut app, b, case);
            for (name, check) in CHECKS {
                let mut rig = Rig {
                    app: &mut app,
                    b,
                    dice: Dice(case.seed),
                    case,
                };
                // one run says every case that fails, so a failed check does not end the test
                if let Err(why) = catch_unwind(AssertUnwindSafe(|| check(&mut rig))) {
                    let why = why
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| why.downcast_ref::<&str>().copied())
                        .unwrap_or("a panic with no words");
                    failed.push(format!("{name}: {case:?}: {why}"));
                    button(rig.app, 1, (0.0, 0.0), false);
                }
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
        drop((stub, app, rt));
    })
    .unwrap();
}

/// A press on the thumb and a move sideways keep the top line, also after more presses, at random lines of long files.
#[test]
fn a_press_on_the_thumb_and_a_move_sideways_keep_the_line() {
    saman::entry(|b| {
        let rt = pool();
        let mut moved = Vec::new();
        for (lines, seed) in [(2_000, 31), (20_000, 32), (100_000, 33)] {
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, _file) =
                file_of(b, &rt, dir.path(), &numbered_lines(lines as usize));
            crate::pointer_scale::on_a_display(&mut app, 1);
            for (scale120, zoom) in [(120, 0), (150, 0), (210, 1), (289, 1), (480, 0)] {
                let case = Case {
                    scale120,
                    zoom,
                    size: (1440, 900),
                    seed,
                };
                apply(&mut app, b, case);
                let mut rig = Rig {
                    app: &mut app,
                    b,
                    dice: Dice(seed + scale120),
                    case,
                };
                moved.extend(rig.sideways(lines));
            }
            drop((stub, app));
        }
        assert!(moved.is_empty(), "{}", moved.join("\n"));
        drop(rt);
    })
    .unwrap();
}
