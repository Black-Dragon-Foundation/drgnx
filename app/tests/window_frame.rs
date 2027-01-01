//! The window's own frame (docs/develop/ui.md, "The window's own frame"): what a press on the title row and at an edge
//! asks of the desktop, the titles it gets, and what gives way in a narrow window.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the pointer comes in as records with their times through
//! `App::step`, and the desktop is the tests' recording one (`common::acts`, `common::titles`).

use drgnx::frame::App;
use mynd::{LpRect, Role};

use crate::common;
use crate::explorer::pool;
use crate::thumb::file_of;

fn mid(r: LpRect) -> (f32, f32) {
    (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0)
}

fn part(app: &App, tag: &str) -> LpRect {
    app.place_of(1, tag).unwrap_or_else(|| panic!("no {tag}"))
}

/// The end of R to the right.
fn end(r: LpRect) -> f32 {
    r.x.0 + r.w.0
}

#[test]
fn the_desktop_gets_the_file_and_the_project_as_the_title() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
        common::turn(&mut app, b, 1);
        let last = common::titles().pop();
        assert_eq!(last, Some((1, "long.txt, proj".to_owned())));
        common::turn(&mut app, b, 1);
        assert_eq!(common::titles(), [], "it is asked for a change only");
        // a window is made with its title, so nothing is asked for one with the project alone
        app.add_window(2, (900, 700), 120);
        common::turn(&mut app, b, 1);
        assert_eq!(common::titles(), []);
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_branch_stands_in_the_status_bar_only() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
        assert!(app.place_of(1, "branch").is_none(), "no branch is known");
        let name = "a-branch-with-a-name-that-is-far-too-long-for-a-status-bar";
        app.made_branch(name, 2, 1);
        common::draw(&mut app, b, 1);
        let branch = part(&app, "branch");
        assert!(branch.y.0 > 870.0, "{branch:?}");
        let named: Vec<_> = app
            .window_boxes(1)
            .into_iter()
            .filter(|x| x.text == name)
            .collect();
        assert_eq!(named.len(), 1, "{named:?}");
        assert!(named[0].rect.w.0 <= 200.0, "{named:?}");
        let text = app.window_text(1);
        assert!(
            text.contains('\u{2191}') && text.contains('\u{2193}'),
            "{text}"
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_narrow_title_row_keeps_room_to_move_the_window() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
        let whole = part(&app, "title-name").w.0;
        for wide in [1920, 1440, 960, 800, 640, 560, 480, 400] {
            common::configure(&mut app, 1, (wide, 600));
            common::draw(&mut app, b, 1);
            let (name, search) = (part(&app, "title-name"), part(&app, "title-search"));
            let buttons = part(&app, "title-buttons");
            let free = buttons.x.0 - end(search);
            assert!(free >= 60.0, "{wide}: {free} px are free");
            assert!(end(buttons) <= wide as f32, "{wide}: {buttons:?}");
            assert_eq!(search.w.0, 26.0, "{wide}: only the icon");
            assert_eq!(search.x.0, end(name) + 10.0, "{wide}: beside the name");
            assert_eq!(name.w.0, whole, "{wide}: a short name is whole");
            assert_eq!(name.x.0, 8.0);
        }
        let says = app.role_and_name_of(1, "title-search");
        let want = (Role::Button, "Search files and commands".to_owned());
        assert_eq!(
            says,
            Some(want),
            "the icon says to a screen reader what it opens"
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The moves and the resizes that a press starts. A system that has them from its own title bar and band
/// (`drgnx::platform::DESKTOPS_OWN`) runs none of them.
mod gestures {
    use super::*;
    use crate::thumb::{motion, pointer};
    use drgnx::frame::WindowAct;
    use skel::api::*;
    use skel::event::*;

    const LEFT: u32 = 0x110;
    const RIGHT: u32 = 0x111;
    const MIDDLE: u32 = 0x112;
    /// A place of the title row with nothing in it (1440 px wide).
    const FREE: (f32, f32) = (300.0, 19.0);
    const MS: u64 = 1_000_000;

    /// BUTTON goes down or up at AT in window 1, at the time MS.
    fn button(app: &mut App, button: u32, at: (f32, f32), down: bool, ms: u64) {
        let ev = PointerEv {
            x: f64::from(at.0),
            y: f64::from(at.1),
            button,
            state: if down { NHSHELL_BUTTON_PRESSED } else { 0 },
        };
        app.step(Record::new(ShellEvent::Button(ev), 1, ms * MS))
            .expect("the button");
    }

    /// A click of BUTTON at AT, and its turn; then what the desktop was asked.
    fn click(
        app: &mut App,
        b: &saman::Blocking,
        which: u32,
        at: (f32, f32),
        ms: u64,
    ) -> Vec<(u64, WindowAct)> {
        motion(app, 1, at);
        button(app, which, at, true, ms);
        button(app, which, at, false, ms + 40);
        common::turn(app, b, 1);
        common::acts()
    }

    /// BUTTON goes down at AT in window 1 and stays down over a turn: what the desktop was asked. It goes up then. A
    /// resize goes to the desktop only while the button is down, so a [`click`] never shows one.
    fn pressed(
        app: &mut App,
        b: &saman::Blocking,
        which: u32,
        at: (f32, f32),
    ) -> Vec<(u64, WindowAct)> {
        motion(app, 1, at);
        button(app, which, at, true, 0);
        common::turn(app, b, 1);
        let got = common::acts();
        button(app, which, at, false, 40);
        common::turn(app, b, 1);
        common::acts();
        got
    }

    /// The window is told SIZE and its STATES.
    fn told(app: &mut App, b: &saman::Blocking, states: u32) {
        let ev = ConfigureEv {
            w: 1440,
            h: 900,
            states,
            serial: 9,
        };
        pointer(app, 1, ShellEvent::Configure(ev));
        common::draw(app, b, 1);
    }

    fn quiet(app: &mut App, what: &str) {
        assert!(app.palette_mode(1).is_none(), "{what}: the palette is open");
        assert!(app.project_boxes(1).is_empty(), "{what}: the list is open");
    }

    #[test]
    fn a_press_on_the_title_row_that_moves_moves_the_window() {
        if drgnx::platform::DESKTOPS_OWN {
            return;
        }
        saman::entry(|b| {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
            let name = mid(part(&app, "title-name"));
            let search = mid(part(&app, "title-search"));
            common::acts();
            for at in [FREE, name, search] {
                motion(&mut app, 1, at);
                button(&mut app, LEFT, at, true, 0);
                motion(&mut app, 1, (at.0 + 3.0, at.1));
                common::turn(&mut app, b, 1);
                assert_eq!(common::acts(), [], "3 px from {at:?}");
                motion(&mut app, 1, (at.0 + 6.0, at.1));
                motion(&mut app, 1, (at.0 + 60.0, at.1));
                common::turn(&mut app, b, 1);
                assert_eq!(common::acts(), [(1, WindowAct::Move)], "from {at:?}");
                button(&mut app, LEFT, at, false, 0);
                common::turn(&mut app, b, 1);
                quiet(&mut app, "after a move");
            }
            // the button went up before the desktop was asked: there is nothing to move
            motion(&mut app, 1, FREE);
            button(&mut app, LEFT, FREE, true, 0);
            motion(&mut app, 1, (400.0, 19.0));
            button(&mut app, LEFT, (400.0, 19.0), false, 0);
            common::turn(&mut app, b, 1);
            assert_eq!(common::acts(), []);
            // a button of the window keeps its press
            let maximise = common::middle(&mut app, 1, "Maximise");
            motion(&mut app, 1, maximise);
            button(&mut app, LEFT, maximise, true, 0);
            motion(&mut app, 1, (maximise.0 - 200.0, maximise.1));
            common::turn(&mut app, b, 1);
            assert_eq!(common::acts(), []);
            button(&mut app, LEFT, (maximise.0 - 200.0, maximise.1), false, 0);
            // a click with no move opens what it is on
            click(&mut app, b, LEFT, name, 0);
            assert!(!app.project_boxes(1).is_empty(), "the name's list");
            click(&mut app, b, LEFT, name, 0);
            click(&mut app, b, LEFT, search, 0);
            assert!(app.palette_mode(1).is_some(), "the icon's palette");
            drop((stub, app, rt));
        })
        .unwrap();
    }

    #[test]
    fn a_double_click_on_the_title_row_changes_the_size() {
        if drgnx::platform::DESKTOPS_OWN {
            return;
        }
        saman::entry(|b| {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
            let search = mid(part(&app, "title-search"));
            let name = mid(part(&app, "title-name"));
            common::acts();
            assert_eq!(click(&mut app, b, LEFT, FREE, 1000), []);
            let large = [(1, WindowAct::Maximise(true))];
            assert_eq!(click(&mut app, b, LEFT, FREE, 1200), large);
            // a third press begins anew
            assert_eq!(click(&mut app, b, LEFT, FREE, 1400), []);
            told(&mut app, b, NHSHELL_STATE_MAXIMIZED);
            assert_eq!(click(&mut app, b, LEFT, FREE, 3000), []);
            let back = [(1, WindowAct::Maximise(false))];
            assert_eq!(click(&mut app, b, LEFT, FREE, 3200), back);
            told(&mut app, b, 0);
            // too late, and too far
            click(&mut app, b, LEFT, FREE, 5000);
            assert_eq!(click(&mut app, b, LEFT, FREE, 5600), []);
            click(&mut app, b, LEFT, FREE, 7000);
            assert_eq!(click(&mut app, b, LEFT, (320.0, 19.0), 7100), []);
            // on the name and the icon the second press does nothing: what the first one opened stays
            click(&mut app, b, LEFT, name, 9000);
            assert_eq!(click(&mut app, b, LEFT, name, 9200), []);
            assert!(!app.project_boxes(1).is_empty(), "the list stays");
            click(&mut app, b, LEFT, name, 11_000);
            quiet(&mut app, "a click on the name of the open list");
            click(&mut app, b, LEFT, search, 13_000);
            assert_eq!(click(&mut app, b, LEFT, search, 13_200), []);
            assert!(app.palette_mode(1).is_some(), "the palette stays");
            drop((stub, app, rt));
        })
        .unwrap();
    }

    #[test]
    fn the_right_button_asks_for_the_desktops_menu() {
        if drgnx::platform::DESKTOPS_OWN {
            return;
        }
        saman::entry(|b| {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
            let search = mid(part(&app, "title-search"));
            common::acts();
            let menu = [(1, WindowAct::Menu { x: 300, y: 19 })];
            assert_eq!(click(&mut app, b, RIGHT, FREE, 0), menu);
            assert_eq!(click(&mut app, b, MIDDLE, FREE, 0), []);
            assert_eq!(click(&mut app, b, RIGHT, search, 0), []);
            drop((stub, app, rt));
        })
        .unwrap();
    }

    #[test]
    fn the_edges_resize_the_window() {
        const NWSE: u32 = NHSHELL_CURSOR_RESIZE_NWSE;
        const NESW: u32 = NHSHELL_CURSOR_RESIZE_NESW;
        const EW: u32 = NHSHELL_CURSOR_RESIZE_EW;
        const NS: u32 = NHSHELL_CURSOR_RESIZE_NS;
        const T: u32 = NHSHELL_EDGE_TOP;
        const D: u32 = NHSHELL_EDGE_BOTTOM;
        const L: u32 = NHSHELL_EDGE_LEFT;
        const R: u32 = NHSHELL_EDGE_RIGHT;
        if drgnx::platform::DESKTOPS_OWN {
            return;
        }
        saman::entry(|b| {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
            // the band is the room beside the cards: it lies over none, so over no scroll bar
            for card in app.cards(1) {
                assert!(card.x.0 >= 6.0 && end(card) <= 1434.0, "{card:?}");
            }
            common::acts();
            for (at, edges, shape) in [
                ((2.0, 450.0), L, EW),
                ((1437.0, 450.0), R, EW),
                ((300.0, 2.0), T, NS),
                ((720.0, 897.0), D, NS),
                ((2.0, 2.0), T | L, NWSE),
                ((12.0, 2.0), T | L, NWSE),
                ((1437.0, 890.0), D | R, NWSE),
                ((1437.0, 2.0), T | R, NESW),
                ((2.0, 897.0), D | L, NESW),
            ] {
                motion(&mut app, 1, at);
                assert_eq!(app.pointer_shape(), Some((1, shape)), "over {at:?}");
                button(&mut app, LEFT, at, true, 0);
                common::turn(&mut app, b, 1);
                assert_eq!(common::acts(), [(1, WindowAct::Resize(edges))], "{at:?}");
                button(&mut app, LEFT, at, false, 0);
                common::turn(&mut app, b, 1);
                assert_eq!(common::acts(), [], "the release at {at:?}");
            }
            // just inside the band there is no edge
            for at in [(7.0, 450.0), (1432.0, 450.0), (300.0, 7.0)] {
                assert_eq!(pressed(&mut app, b, LEFT, at), [], "at {at:?}");
            }
            drop((stub, app, rt));
        })
        .unwrap();
    }

    #[test]
    fn an_edge_that_the_desktop_holds_has_no_band() {
        if drgnx::platform::DESKTOPS_OWN {
            return;
        }
        saman::entry(|b| {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
            common::acts();
            let (left, right) = ((2.0, 450.0), (1437.0, 450.0));
            for states in [NHSHELL_STATE_MAXIMIZED, NHSHELL_STATE_FULLSCREEN] {
                told(&mut app, b, states);
                assert_eq!(pressed(&mut app, b, LEFT, left), []);
                assert_eq!(pressed(&mut app, b, LEFT, right), []);
            }
            told(&mut app, b, NHSHELL_STATE_TILED_R);
            assert_eq!(pressed(&mut app, b, LEFT, right), []);
            let tiled = NHSHELL_STATE_TILED_L | NHSHELL_STATE_TILED_T | NHSHELL_STATE_TILED_B;
            told(&mut app, b, tiled);
            assert_eq!(pressed(&mut app, b, LEFT, left), []);
            let got = pressed(&mut app, b, LEFT, right);
            assert_eq!(got, [(1, WindowAct::Resize(NHSHELL_EDGE_RIGHT))]);
            drop((stub, app, rt));
        })
        .unwrap();
    }

    #[test]
    fn the_band_is_as_wide_on_a_display_of_scale_two() {
        if drgnx::platform::DESKTOPS_OWN {
            return;
        }
        saman::entry(|b| {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
            app.add_window(2, (1440, 900), 240);
            common::configure(&mut app, 2, (1440, 900));
            common::draw(&mut app, b, 2);
            for (x, shape) in [
                (11.0, NHSHELL_CURSOR_RESIZE_EW),
                (12.0, NHSHELL_CURSOR_DEFAULT),
            ] {
                motion(&mut app, 2, (x, 900.0));
                assert_eq!(app.pointer_shape(), Some((2, shape)), "at {x} px");
            }
            drop((stub, app, rt));
        })
        .unwrap();
    }
}
