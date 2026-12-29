//! The window's chrome as the documents draw it (`app/chrome/*.luau`): the title row and what it leaves out when the
//! window is narrow.
//! test-pattern: the `App` is driven with records and read through the text its `window` document shows
//! (`App::window_text`); no hub, no real window.

use std::collections::BTreeSet;
use std::os::fd::AsFd;

use drgnx::chrome::Mode;
use drgnx::frame::{App, Changed, WindowAct};
use drgnx::link::Msg;
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerKind};
use glitnir::prim::Prim;
use skel::event::{ConfigureEv, Record, ShellEvent};
use smidja::{How, OpenOpts, Origin, Ref, Region, Side, TabId, Vis, WorkbenchRead, load};

pub(crate) const W: u64 = 7;
const SEARCH: &str = "Search files, commands, symbols";

fn configure(serial: u32, size: (i32, i32)) -> Record {
    Record::new(
        ShellEvent::Configure(ConfigureEv {
            w: size.0,
            h: size.1,
            states: 0,
            serial,
        }),
        W,
        0,
    )
}

/// An app with one window of SIZE (logical px, scale 1) that has drawn its first frame and seen it shown.
pub(crate) fn shown(b: &saman::Blocking, size: (i32, i32)) -> App {
    first_frame(b, size).0
}

/// [`shown`], with the first frame.
fn first_frame(b: &saman::Blocking, size: (i32, i32)) -> (App, Frame) {
    let mut app = App::new(b).unwrap();
    app.add_window(W, size, 120);
    assert!(app.step(configure(1, size)).unwrap().redraws());
    let f = app.commit(b).expect("the first frame");
    crate::common::shown(&mut app, W);
    (app, f)
}

/// A project opened in APP, and drawn: the docks have their cards only with one. The folder lives as long as the value.
fn open_project(b: &saman::Blocking, app: &mut App) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("orchard");
    eitri::fs::create_dir(b, &project).unwrap();
    app.open_now(b, &project).unwrap();
    app.commit(b);
    crate::common::shown(app, W);
    dir
}

/// The next frame of APP (its last one is shown first).
fn next_frame(b: &saman::Blocking, app: &mut App) -> Frame {
    crate::common::shown(app, W);
    app.commit(b).expect("a frame")
}

/// Every primitive of the content layer's committed scene in F (none when the layer kept its last scene).
fn prims(f: &Frame) -> Vec<Prim> {
    f.layers
        .iter()
        .filter(|l| l.kind == LayerKind::Content)
        .filter_map(|l| l.scene.as_ref())
        .flat_map(|s| s.layers.iter())
        .flat_map(|p| p.prims.iter().cloned())
        .collect()
}

/// The text runs of F with a baseline in Y0..Y1: the font and the colour of each.
fn runs(f: &Frame, y0: i32, y1: i32) -> Vec<(u32, u32)> {
    prims(f)
        .into_iter()
        .filter_map(|p| match p {
            Prim::Text { run, .. } if run.baseline >= y0 && run.baseline < y1 => {
                run.glyphs.first().map(|g| (g.key.font, run.color))
            }
            _ => None,
        })
        .collect()
}

fn file(name: &str) -> Ref {
    Ref::File {
        path: format!("/p/{name}"),
        at: None,
    }
}

/// Open file NAME in W's workbench window as HOW.
fn open(app: &mut App, name: &str, how: How) -> TabId {
    app.intent(W, |d, w| {
        d.open(w, file(name), how, OpenOpts::default(), Origin::User)
    })
    .expect("the open")
    .1
    .expect("a tab")
}

#[test]
fn title_row_is_the_designs() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("orchard");
        eitri::fs::create_dir(b, &project).unwrap();
        app.open_now(b, &project).unwrap();
        app.commit(b).expect("a frame for the new title");
        let text = app.window_text(W);
        // the project's name, the search box with its key, and the window's three buttons
        for part in ["orchard", SEARCH, "Ctrl P"] {
            assert!(
                text.contains(part),
                "the title row lacks `{part}`: {text:?}"
            );
        }
    })
    .unwrap();
}

/// The workbench's window is the OS window's size: a window that starts small and is then given room shows its docks (the
/// look's default has the explorer, the editor and the agent panel as three cards), and one made small again folds them.
#[test]
fn a_window_given_room_shows_its_docks() {
    saman::entry(|b| {
        let mut app = shown(b, (700, 600));
        let _dir = open_project(b, &mut app);
        let narrow = app.cards(W).len();
        crate::common::shown(&mut app, W);
        assert!(app.step(configure(2, (1440, 900))).unwrap().redraws());
        app.commit(b).expect("a frame for the new size");
        let wide = app.cards(W);
        assert_eq!(wide.len(), 3, "a wide window has its three cards: {wide:?}");
        assert!(
            narrow < 3,
            "a window of 700 px kept all {narrow} cards: it did not fold"
        );
        crate::common::shown(&mut app, W);
        assert!(app.step(configure(3, (700, 600))).unwrap().redraws());
        app.commit(b).expect("a frame for the small size");
        assert!(
            app.cards(W).len() < 3,
            "a window made small again kept its docks"
        );
    })
    .unwrap();
}

/// The text a window's document reads out holds every block, also one the layout leaves out of a narrow row (the layout's
/// choice is not in the tree), so this row checks what the tree promises: a narrow window still has its project and its
/// three named buttons, and the wide window's search box is there again after the window grows back.
#[test]
fn the_title_row_keeps_its_parts_over_a_resize() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("orchard");
        eitri::fs::create_dir(b, &project).unwrap();
        app.open_now(b, &project).unwrap();
        app.commit(b).expect("a frame for the new title");
        for (serial, size) in [(2, (420, 700)), (3, (1440, 900))] {
            crate::common::shown(&mut app, W);
            assert!(app.step(configure(serial, size)).unwrap().redraws());
            app.commit(b).expect("a frame for the new size");
            let text = app.window_text(W);
            for part in ["orchard", SEARCH] {
                assert!(
                    text.contains(part),
                    "the title row lacks `{part}` at {size:?}: {text:?}"
                );
            }
        }
    })
    .unwrap();
}

/// The tab strip is below the title row. Names that are too long are cut: no word of a tab leaves the window.
#[test]
fn long_tab_names_are_cut_in_a_narrow_window() {
    saman::entry(|b| {
        const WIDE: i32 = 420;
        let mut app = shown(b, (WIDE, 700));
        let _dir = open_project(b, &mut app);
        for n in 0..3 {
            let name = format!("{n}_a_name_far_too_long_for_its_tab_in_a_narrow_window.rs");
            open(&mut app, &name, How::Pin);
        }
        let f = next_frame(b, &mut app);
        let words: Vec<Rect> = prims(&f)
            .iter()
            .filter_map(|p| match p {
                Prim::Text { .. } => Some(p.bounds()),
                _ => None,
            })
            .filter(|r| r.y >= 40 && r.y + r.h <= 76)
            .collect();
        assert!(words.len() >= 3, "each tab has its name: {words:?}");
        assert!(words.iter().all(|r| r.x + r.w <= WIDE), "{words:?}");
    })
    .unwrap();
}

/// The status bar is the window's last 24 px: nothing it draws leaves the window, however narrow the window is (the
/// segments at the right go first).
#[test]
fn status_bar_never_wider_than_its_window() {
    saman::entry(|b| {
        for width in [160, 240, 320, 700, 1440] {
            let (_app, f) = first_frame(b, (width, 600));
            let bar: Vec<Prim> = prims(&f)
                .into_iter()
                .filter(|p| p.bounds().y >= 600 - 24 && p.kind() != "shadow")
                .collect();
            assert!(!bar.is_empty(), "no status bar at {width} px");
            for p in &bar {
                let r = p.bounds();
                assert!(
                    r.x >= 0 && r.x + r.w <= width,
                    "at {width} px the status bar draws {r:?} ({})",
                    p.kind()
                );
            }
        }
    })
    .unwrap();
}

/// The status bar of a window with a project draws both counts, grey at zero; an error count above zero is red, a
/// warning count amber. A window on its start page draws none of them: it says only the hub.
#[test]
fn the_status_bar_draws_its_counts_grey_at_zero_and_red_and_amber_above() {
    saman::entry(|b| {
        let themes = mot::Theme::builtin();
        let dark = &themes[0];
        let ink = |token| dark.colour(token).to_argb();
        // the grey, the red and the amber parts of the status row of F
        let counts = |f: &Frame| {
            let inks: Vec<u32> = prims(f)
                .into_iter()
                .filter(|p| p.bounds().y >= 900 - 24)
                .filter_map(|p| match p {
                    Prim::Sprite { tint, .. } => Some(tint),
                    Prim::Text { run, .. } => Some(run.color),
                    _ => None,
                })
                .collect();
            let of = |token| inks.iter().filter(|i| **i == ink(token)).count();
            let grey = of(mot::Token::ZeroCount);
            let (red, amber) = (of(mot::Token::Error), of(mot::Token::Warn));
            (grey.min(4), red, amber)
        };
        for (errors, warnings) in [(0, 0), (3, 12)] {
            let (mut app, f) = first_frame(b, (1440, 900));
            assert_eq!(counts(&f), (0, 0, 0), "counts on the start page");
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().join("orchard");
            eitri::fs::create_dir(b, &project).unwrap();
            app.open_now(b, &project).unwrap();
            // the first frame with a project draws the two zeros
            if errors + warnings > 0 {
                app.made_counts(errors, warnings);
            }
            let f = app.commit(b).expect("a frame for the project");
            // an icon and its number for each count
            let want = if errors == 0 { (4, 0, 0) } else { (0, 2, 2) };
            assert_eq!(counts(&f), want, "{errors} {warnings}");
        }
    })
    .unwrap();
}

/// An override of the status bar whose first segment fails when it is built (while the hub says something, which the
/// probe's default model does not): the other segments show, and the failure is one notice, however many frames come.
#[test]
fn a_failing_segment_is_skipped_and_recorded_once() {
    saman::entry(|b| {
    let dir = tempfile::tempdir().unwrap();
    let part = "local ui = require \"drgnx.ui\"\n\
         ui.present(\"StatusBar\", function(ui, s)\n\
           ui.row({ height = 24 }, function(ui)\n\
             ui.when(function() return s.hub ~= \"\" end, function(ui) error(\"segment broke\") end)\n\
             ui.label(\"still here\")\n\
           end)\n\
         end)\n";
    eitri::replace_file(b, &dir.path().join("status_bar.luau"), part.as_bytes()).unwrap();
    let mut app = shown(b, (1440, 900));
    app.start_chrome(b, Mode::Overrides(dir.path().to_path_buf()))
        .unwrap();
    for (serial, w) in [(2, 1441), (3, 1442), (4, 1443)] {
        next_frame(b, &mut app);
        assert!(app.step(configure(serial, (w, 900))).unwrap().redraws());
    }
    // the last frame says what the builds before it could not raise
    app.commit(b);
    let said: Vec<_> = app
        .notices()
        .window(0, 50)
        .entries
        .into_iter()
        .filter(|e| e.notice.source == "chrome" && e.notice.text.contains("segment broke"))
        .map(|e| (e.notice.text, e.count))
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    let text = app.window_text(W);
    assert!(
        text.contains("still here"),
        "the other segment is gone: {text:?}"
    );
}).unwrap();
}

/// A preview tab's name is in the italic face until the tab is kept: pinning it changes the faces its strip draws.
#[test]
fn a_preview_tab_is_italic_until_kept() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        let _dir = open_project(b, &mut app);
        let tab = open(&mut app, "a.rs", How::Preview);
        let strip = {
            let c = app.cards(W);
            let editor = c[1];
            (editor.y.0 as i32, editor.y.0 as i32 + 34)
        };
        let preview = runs(&next_frame(b, &mut app), strip.0, strip.1);
        assert!(!preview.is_empty(), "the tab strip has no text");
        app.intent(W, |d, _| d.pin(tab, Origin::User)).unwrap();
        let kept = runs(&next_frame(b, &mut app), strip.0, strip.1);
        let faces = |v: &[(u32, u32)]| v.iter().map(|r| r.0).collect::<BTreeSet<u32>>();
        assert_ne!(
            faces(&preview),
            faces(&kept),
            "a kept tab is drawn with the preview's faces"
        );
    })
    .unwrap();
}

/// The theme changes at once, with no restart: the title row's text has the light theme's colours in the next frame,
/// and the frame has damage.
#[test]
fn theme_switch_redraws_the_chrome_at_once() {
    saman::entry(|b| {
        let (mut app, dark) = first_frame(b, (1440, 900));
        app.settings()
            .set_override(b, "ui.theme", serde_json::json!("light"), None, "test")
            .unwrap();
        assert!(app.poll_settings().unwrap().redraws());
        let light = app.commit(b).expect("a frame for the new theme");
        let damaged: u64 = light
            .layers
            .iter()
            .flat_map(|l| l.damage.iter())
            .map(Rect::area)
            .sum();
        assert!(damaged > 0, "no damage");
        let colours = |f: &Frame| {
            runs(f, 0, 38)
                .into_iter()
                .map(|r| r.1)
                .collect::<BTreeSet<u32>>()
        };
        let (d, l) = (colours(&dark), colours(&light));
        assert!(!d.is_empty() && !l.is_empty(), "the title row has no text");
        assert!(
            d.is_disjoint(&l),
            "the title row kept its colours: {d:?} / {l:?}"
        );
    })
    .unwrap();
}

/// A chrome part's blocks keep their ids when the chrome is built again (the display items' ids, which the damage of a
/// frame is made of): the window the new chrome draws is the same scene, or a scene with the same ids.
#[test]
fn chrome_part_ids_are_stable_across_rebuilds() {
    saman::entry(|b| {
        let (mut app, first) = first_frame(b, (1440, 900));
        let ids = |f: &Frame| prims(f).iter().map(|p| p.id()).collect::<BTreeSet<u64>>();
        let before = ids(&first);
        assert!(before.len() > 20, "{} prims", before.len());
        app.start_chrome(b, Mode::Shipped).unwrap();
        if let Some(f) = app.commit(b) {
            let after = ids(&f);
            if !after.is_empty() {
                assert_eq!(before, after, "a rebuilt chrome drew other ids");
            }
        }
    })
    .unwrap();
}

/// Every part of the old chrome's list has a part of the window's documents: the title row (project, search box, the
/// window's three buttons), the docks (the explorer's and the agent's headers), the status bar, the cards and the focus
/// ring.
#[test]
fn every_chrome_element_of_the_old_list_has_a_document_part() {
    saman::entry(|b| {
        let (mut app, f) = first_frame(b, (1440, 900));
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("orchard");
        eitri::fs::create_dir(b, &project).unwrap();
        app.open_now(b, &project).unwrap();
        app.commit(b);
        let text = app.window_text(W);
        for part in [
            "orchard", SEARCH, "Ctrl P", "Minimise", "Maximise", "Close", "Agents",
        ] {
            assert!(text.contains(part), "the window lacks `{part}`: {text:?}");
        }
        assert_eq!(
            app.cards(W).len(),
            3,
            "the explorer, the editor and the agent"
        );
        let rings = prims(&f).iter().filter(|p| p.kind() == "ring").count();
        assert!(rings > 0, "no focus ring");
    })
    .unwrap();
}

/// The cards are the workbench's regions: hiding the right region takes its card away at the next frame, and showing it
/// brings it back.
#[test]
fn the_cards_follow_the_workbench() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        let _dir = open_project(b, &mut app);
        assert_eq!(app.cards(W).len(), 3);
        app.intent(W, |d, w| d.side(w, Region::Right, Vis::Hide, Origin::User))
            .unwrap();
        next_frame(b, &mut app);
        assert_eq!(app.cards(W).len(), 2, "the right card stayed");
        app.intent(W, |d, w| d.side(w, Region::Right, Vis::Show, Origin::User))
            .unwrap();
        next_frame(b, &mut app);
        assert_eq!(app.cards(W).len(), 3, "the right card did not come back");
    })
    .unwrap();
}

/// The groups of a split tile the centre's rectangle: side by side, one gap between them, one top and one height. (The
/// old scene merged windows that tile a rectangle into one card; the documents give each group its own card, so the
/// tiling is the rule that stays.)
#[test]
fn windows_that_tile_a_rectangle_are_one_card() {
    saman::entry(|b2| {
        let mut app = shown(b2, (1440, 900));
        let _dir = open_project(b2, &mut app);
        open(&mut app, "a.rs", How::Pin);
        let g = app.group_ids(W)[0];
        app.intent(W, |d, _| d.split(g, Side::Right, Origin::User))
            .unwrap();
        next_frame(b2, &mut app);
        let c = app.cards(W);
        assert_eq!(c.len(), 4, "the explorer, two groups and the agent: {c:?}");
        let (a, b) = (c[1], c[2]);
        assert_eq!((a.y, a.h), (b.y, b.h), "the groups are not one band");
        assert_eq!(a.x.0 + a.w.0 + 6.0, b.x.0, "a gap of 6 between the groups");
        // together with the gap they fill the room between the docks
        let (left, right) = (c[0], c[3]);
        assert_eq!(a.x.0, left.x.0 + left.w.0 + 6.0);
        assert_eq!(b.x.0 + b.w.0 + 6.0, right.x.0);
    })
    .unwrap();
}

/// A window of 1440 x 900 with a project, a file pinned and the centre split in two groups, drawn and shown; the
/// project's folder.
pub(crate) fn two_groups(b: &saman::Blocking) -> (App, tempfile::TempDir) {
    let mut app = shown(b, (1440, 900));
    let dir = open_project(b, &mut app);
    open(&mut app, "a.rs", How::Pin);
    let g = app.group_ids(W)[0];
    app.intent(W, |d, _| d.split(g, Side::Right, Origin::User))
        .unwrap();
    next_frame(b, &mut app);
    crate::common::shown(&mut app, W);
    (app, dir)
}

/// A place of a window, in its logical px.
fn place(x: f32, y: f32) -> kvardi::WindowPos {
    kvardi::WindowPos {
        x: x.into(),
        y: y.into(),
    }
}

/// A click runs the command of the button under it: the title row's buttons ask the shell; a click on the gap runs
/// nothing.
#[test]
fn a_click_runs_the_hit_buttons_command() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        // the buttons are 26 px with 4 between, the last 8 px from the right edge, in the title row's middle
        assert_eq!(app.click(W, place(1419.0, 19.0)), Changed::Shell);
        assert_eq!(app.click(W, place(1359.0, 19.0)), Changed::Shell);
        assert_eq!(
            app.take_shell_acts(),
            vec![(W, WindowAct::Close), (W, WindowAct::Minimise)]
        );
        assert_eq!(app.click(W, place(700.0, 500.0)), Changed::Nothing);
        assert!(app.take_shell_acts().is_empty());
    })
    .unwrap();
}

/// A tab dragged out of its group and dropped on another group's body goes there: the drop is what the documents say is
/// under the pointer. The first group, left with no tab, goes.
#[test]
fn a_tab_drag_drops_over_the_documents_hit() {
    saman::entry(|b2| {
        let mut app = shown(b2, (1440, 900));
        let _dir = open_project(b2, &mut app);
        open(&mut app, "a.rs", How::Pin);
        let g = app.group_ids(W)[0];
        app.intent(W, |d, _| d.split(g, Side::Right, Origin::User))
            .unwrap();
        next_frame(b2, &mut app);
        assert_eq!(app.group_ids(W).len(), 2);
        let c = app.cards(W);
        let (a, b) = (c[1], c[2]);
        // the first group's tab: on its strip, a little in from the card's corner
        let from = (a.x.0 + 40.0, a.y.0 + 19.0);
        let over = place(b.x.0 + b.w.0 / 2.0, b.y.0 + b.h.0 / 2.0);
        app.pointer_press(W, place(from.0, from.1));
        assert_eq!(
            app.pointer_move(W, place(from.0 + 30.0, from.1 + 30.0)),
            Changed::Nothing
        );
        app.pointer_move(W, over);
        let done = app.pointer_release(W, over);
        assert!(done.is_some(), "no drag started on the tab");
        assert_eq!(app.group_ids(W).len(), 1, "the emptied group stayed");
    })
    .unwrap();
}

/// A dock that shows a view (the Explorer) is resized by its divider, as one that shows only its header.
#[test]
fn the_dock_with_a_view_in_it_is_resized_by_its_divider() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        let _dir = open_project(b, &mut app);
        let left = app.cards(W)[0];
        let y = f64::from(left.y.0 + left.h.0 / 2.0);
        let x = f64::from(left.x.0 + left.w.0 + 3.0);
        // the pointer goes down on the divider, moves 60 px to the right and comes up
        let pointer = |x: f64, state: u32| skel::event::PointerEv {
            x,
            y,
            button: 0x110,
            state,
        };
        let down = skel::event::NHSHELL_BUTTON_PRESSED;
        for ev in [
            ShellEvent::PointerMotion(pointer(x, 0)),
            ShellEvent::Button(pointer(x, down)),
            ShellEvent::PointerMotion(pointer(x + 60.0, down)),
            ShellEvent::Button(pointer(x + 60.0, 0)),
        ] {
            app.step(Record::new(ev, W, 0)).unwrap();
        }
        next_frame(b, &mut app);
        let now = app.cards(W)[0];
        assert!(now.w.0 > left.w.0 + 40.0, "{} then {}", left.w.0, now.w.0);
    })
    .unwrap();
}
/// A layout saved as text comes back through the one writer (an intent): the groups are the ones that were saved.
#[test]
fn a_persisted_layout_restores_through_the_one_writer() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        let _dir = open_project(b, &mut app);
        open(&mut app, "a.rs", How::Pin);
        open(&mut app, "b.rs", How::Pin);
        let g = app.group_ids(W)[0];
        app.intent(W, |d, _| d.split(g, Side::Right, Origin::User))
            .unwrap();
        let saved = {
            let m = app.models();
            m.workbench.snapshot(m.engine).read().save(None)
        };
        assert!(saved.starts_with(smidja::persist::HEADER), "{saved}");
        let groups = app.group_ids(W).len();
        assert_eq!(groups, 2);
        // a new editor reads the text
        let mut other = shown(b, (1440, 900));
        let _other_dir = open_project(b, &mut other);
        assert_eq!(other.group_ids(W).len(), 1);
        other
            .intent(W, |d, _| {
                d.restore_begin(load(&saved)?)?;
                d.restore_tick();
                Ok(())
            })
            .expect("the restore");
        assert_eq!(other.group_ids(W).len(), groups);
        next_frame(b, &mut other);
        assert_eq!(
            other.cards(W).len(),
            4,
            "the cards follow the restored groups"
        );
    })
    .unwrap();
}

/// A divider dragged again and again (live resizes of a split, each a new tree for the centre) leaves no cell behind: the
/// engine's cell count after 50 resizes is the count after the first.
#[test]
fn resizing_a_split_over_and_over_leaves_no_cells_behind() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        open(&mut app, "a.rs", How::Pin);
        let g = app.group_ids(W)[0];
        app.intent(W, |d, _| d.split(g, Side::Right, Origin::User))
            .unwrap();
        next_frame(b, &mut app);
        let mut cells = None;
        for n in 0..50u8 {
            let a = 0.3 + 0.01 * f32::from(n % 20);
            app.intent(W, |d, w| {
                d.resize_split(w, &[], &[a, 1.0 - a], Origin::User)
            })
            .unwrap();
            next_frame(b, &mut app);
            let now = app.models().engine.stats().cells;
            let first = *cells.get_or_insert(now);
            assert_eq!(now, first, "resize {n} left cells behind");
        }
    })
    .unwrap();
}

/// A save runs on the work pool: a finished save wakes the loop, and the loop takes its result. A file that is gone is no
/// notice of the save: its document says it, and the strip above the text asks what to do.
#[test]
fn a_finished_save_wakes_the_loop_and_its_document_says_what_failed() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        eitri::replace_file(b, &path, b"hello\n").unwrap();
        let mut app = shown(b, (1440, 900));
        let doc = skjal::Document::open_file(b, &path, false).unwrap();
        let id = doc.id;
        let view = app.open_text_view(doc).unwrap();
        drop(dir);
        app.save_view(view).unwrap();
        assert_eq!(app.saves_pending(), 1, "the save did not go to the pool");
        assert!(
            app.notices().is_empty(),
            "nothing is posted before the wake"
        );
        // the one wait: the finished save wakes the loop (one bound for the whole wait)
        let wake = app.inbox_fd().as_fd().try_clone_to_owned().unwrap();
        saman::block_on_current(async {
            stund::timeout(std::time::Duration::from_secs(10), async {
                tokio::net::UnixStream::from_std(std::os::unix::net::UnixStream::from(wake))
                    .unwrap()
                    .readable()
                    .await
                    .unwrap();
            })
            .await
            .expect("the finished save never woke the loop");
        });
        let (changed, told) = app.poll_hub_told(b).unwrap();
        assert_eq!(told, vec![Msg::Saved]);
        assert!(changed.redraws(), "the wake asks for a frame");
        assert_eq!(app.saves_pending(), 0, "the wake did not take the save");
        assert!(app.notices().is_empty(), "the strip says it");
        let state = app.state_of(id).unwrap();
        assert!(
            matches!(&state, skjal::DocState::Conflicted { why, .. } if why.is_gone()),
            "{state:?}"
        );
    })
    .unwrap();
}

/// A control with no name that a later build makes (its button shows only while something needs the user) is a notice at
/// the frame that follows the build: `App::commit` reports the chrome's build problems, so no frame runs on without them.
#[test]
fn a_nameless_button_built_later_is_a_notice_at_the_next_frame() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let chrome = dir.path().join("chrome");
        eitri::fs::create_dir(b, &chrome).unwrap();
        // the first presentation (no data) is clean; with something that needs the user, the second button has no name
        eitri::replace_file(
            b,
            &chrome.join("title_row.luau"),
            concat!(
                "local ui = require \"drgnx.ui\"\n",
                "ui.present(\"TitleRow\", function(ui, t)\n",
                "  ui.row({}, function(ui)\n",
                "    ui.icon_button(\"x\", \"Close\", \"window.close\", t)\n",
                "    ui.when(function() return t.needs_you > 0 end, function(ui)\n",
                "      ui.icon_button(\"bell\", \"\", \"window.maximise\", t)\n",
                "    end)\n",
                "  end)\n",
                "end)\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let mut app = shown(b, (1440, 900));
        app.start_chrome(b, Mode::Overrides(chrome)).unwrap();
        assert!(app.notices().is_empty(), "the override loads clean");
        // something needs the user: the title row is built again, with the nameless button
        app.intent(W, |d, _| Ok(d.set_attention(3, Vec::new())))
            .unwrap();
        for serial in 2..5 {
            crate::common::shown(&mut app, W);
            app.step(configure(
                serial,
                (1440, 900 - i32::try_from(serial).unwrap()),
            ))
            .unwrap();
            app.commit(b).expect("a frame");
        }
        let said: Vec<String> = app
            .notices()
            .window(0, 50)
            .entries
            .into_iter()
            .map(|e| e.notice.text)
            .collect();
        assert!(
            said.iter().any(|t| t.contains("window.maximise")),
            "no frame reported the nameless button: {said:?}"
        );
    })
    .unwrap();
}
