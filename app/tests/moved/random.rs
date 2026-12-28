//! Random input for the moved picture: several changes in one frame, lost pictures, frames that wait behind a busy
//! raster, at fractional scales. The rows of numbers are fixed, so a failure comes again.
//! test-pattern: as the module above it.

use super::*;

/// What a random step does; one that stands here more often is taken more often.
const CHANGES: [&str; 27] = [
    "view.scroll-down",
    "view.scroll-down",
    "view.scroll-up",
    "view.scroll-up",
    "view.page-down",
    "view.page-up",
    "wheel",
    "wheel",
    "wheel",
    "down",
    "shift+down",
    "shift+end",
    "end",
    "home",
    "click",
    "hover",
    "bar",
    "bar",
    "bar",
    "notice",
    "palette",
    "resize",
    "tab",
    "theme",
    "font",
    "zoom",
    "lost",
];

/// A press on the scroll bar of PANE of window ID, at the fraction FROM of its height, a move to the fraction TO, and
/// the release there.
fn bar_drag(app: &mut App, id: u64, pane: mynd::LpRect, scale: f64, (from, to): (f32, f32)) {
    let x = pane.x.0 + pane.w.0 - 6.0;
    let at = |part: f32, state| pointer_at((x, pane.y.0 + part * pane.h.0), scale, state);
    let (from, to) = (at(from, NHSHELL_BUTTON_PRESSED), at(to, 0));
    for ev in [
        ShellEvent::PointerMotion(from),
        ShellEvent::Button(from),
        ShellEvent::PointerMotion(to),
        ShellEvent::Button(to),
    ] {
        app.step(Record::new(ev, id, 0)).unwrap();
    }
}

/// One random change of window ID, with no frame; what it was. FILES are the files that its tabs can show.
fn change(
    app: &mut App,
    b: &saman::Blocking,
    dice: &mut Dice,
    id: u64,
    files: &[&Path],
) -> &'static str {
    let scale = f64::from(app.displays().scale(id).unwrap().effective());
    let what = CHANGES[dice.roll(CHANGES.len() as u32) as usize];
    let panes = views_of(app, id);
    if panes.is_empty() {
        app.pin_file_tab(id, files[0]).unwrap();
        return "a tab again";
    }
    let pane = panes[dice.roll(panes.len() as u32) as usize];
    let n = dice.roll(6);
    let palette = !app.palette_boxes(id).is_empty();
    match what {
        // a press on a row of the palette runs its command, which can close the window
        "click" | "bar" if palette => keys(app, b, id, "escape"),
        "wheel" => wheel(app, b, id, inside(pane), scale, n as i32 - 3),
        "click" => click(app, b, id, inside(pane), scale),
        "hover" => {
            let at = (dice.roll(850) as f32, dice.roll(550) as f32);
            let ev = ShellEvent::PointerMotion(pointer_at(at, scale, 0));
            app.step(Record::new(ev, id, 0)).unwrap();
        }
        // the thumb of the scroll bar is dragged
        "bar" => {
            let from = dice.roll(20) as f32 / 100.0;
            let to = dice.roll(20) as f32 / 100.0;
            bar_drag(app, id, pane, scale, (from, to));
            common::turn_only(app, b);
        }
        "down" | "shift+down" | "shift+end" | "end" | "home" => keys(app, b, id, what),
        "notice" => {
            app.notices().post(Notice {
                source: "test".into(),
                title: format!("Notice {}", dice.roll(1000)),
                text: "It stands over the text.".into(),
                ..Notice::default()
            });
        }
        "palette" if palette => keys(app, b, id, "escape"),
        "palette" => {
            app.palette_open(id, Mode::Commands);
        }
        "resize" => common::configure(app, id, (880 + 13 * n as i32, 590 + 7 * n as i32)),
        "tab" => {
            app.pin_file_tab(id, files[n as usize % files.len()])
                .unwrap();
        }
        "theme" => {
            let name = ["high-contrast", "dark"][n as usize % 2];
            set(app, b, "ui.theme", json!(name));
        }
        "font" => {
            let key = drgnx::fonts::key(stafr::Role::Code, "size");
            set(app, b, &key, json!(12.0 + f64::from(n)));
        }
        "zoom" => {
            let command = ["zoom.pane-in", "zoom.pane-out", "zoom.pane-reset"][n as usize % 3];
            app.command(b, id, command).unwrap();
        }
        "lost" => app.uncommitted(id),
        command => run(app, b, id, command),
    }
    what
}

fn set(app: &mut App, b: &saman::Blocking, key: &str, value: Value) {
    app.settings()
        .set_override(b, key, value, None, "test")
        .unwrap();
    app.poll_settings().unwrap();
}

/// An editor whose windows 1 (two panes) and 2 (at SCALE120) show a long file and have a second one in a tab.
fn two_windows(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    scale120: u32,
) -> (Wire, App, [PathBuf; 2]) {
    let (stub, mut app, file) = editor(b, rt, dir);
    let other = file.with_file_name("other.txt");
    // marks above and below the letters, and lines wider than the pane
    let wide = |i: i32| "fj\u{00c5}\u{1ea4}g| ".repeat((i * 5 % 37) as usize);
    let text: String = (0..700).map(|i| format!("{}{i}\n", wide(i))).collect();
    eitri::fs::write(b, &other, &text).unwrap();
    app.pin_file_tab(1, &other).unwrap();
    crate::pane::read_done(b, rt, &mut app, &other);
    app.pin_file_tab(1, &file).unwrap();
    app.split_file_tab(1, &file).unwrap();
    common::draw(&mut app, b, 1);
    app.add_window(2, (900, 600), scale120);
    common::configure(&mut app, 2, (900, 600));
    app.pin_file_tab(2, &other).unwrap();
    app.pin_file_tab(2, &file).unwrap();
    common::draw(&mut app, b, 2);
    (stub, app, [file, other])
}

/// One to three random changes for each picture, at fractional scales; the first one is a scroll in most steps.
#[test]
fn changes_that_join_in_one_picture_equal_a_full_one() {
    saman::entry(|b| {
        let (mut moves, mut mixed) = (0, 0);
        for (seed, scale120) in [(11, 150), (13, 210)] {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, files) = two_windows(b, &rt, dir.path(), scale120);
            let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
            // the changes' presses on a scroll bar take the thumb in the scaled window too
            let pane = views_of(&mut app, 2)[0];
            let scale = f64::from(app.displays().scale(2).unwrap().effective());
            let was = app.window_rows(2);
            bar_drag(&mut app, 2, pane, scale, (0.05, 0.19));
            common::turn_only(&mut app, b);
            common::draw(&mut app, b, 2);
            assert_ne!(
                app.window_rows(2),
                was,
                "scale {scale120}: the bar was not met"
            );
            let mut p = Painter::over(&mut app, b, &[1, 2]);
            let mut dice = Dice(seed);
            for step in 0..18 {
                let id = 1 + u64::from(dice.roll(3) > 0);
                let mut what = Vec::new();
                if dice.roll(4) > 0 {
                    let scroll = ["view.scroll-down", "view.scroll-up"][dice.roll(5) as usize / 3];
                    run(&mut app, b, id, scroll);
                    what.push(scroll);
                }
                for _ in 0..1 + dice.roll(2) {
                    what.push(change(&mut app, b, &mut dice, id, &files));
                }
                let n = what.len();
                let what =
                    format!("scale {scale120}, seed {seed}, step {step}, window {id}, {what:?}");
                for got in p.settle(&mut app, b, &what) {
                    moves += got.moves.len();
                    mixed += usize::from(!got.moves.is_empty() && n > 1);
                }
                if step % 6 == 5 {
                    p.is_fresh(&mut app, b, id, &what);
                }
            }
            drop((stub, app, rt));
        }
        assert!(moves > 10 && mixed > 5, "{moves} moves, {mixed} joined");
    })
    .unwrap();
}

/// A picture is lost (no buffer was free), and the cursor leaves the view before the next one: the cursor is gone from
/// that one. No picture here has a move.
#[test]
fn a_cursor_that_leaves_after_a_lost_picture_is_gone() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = editor(b, &rt, dir.path());
        let at = inside(views(&mut app)[0]);
        click(&mut app, b, 1, at, 1.0);
        let mut p = Painter::over(&mut app, b, &[1]);
        app.uncommitted(1);
        wheel(&mut app, b, 1, at, 1.0, 40);
        let got = p.settle(&mut app, b, "the scroll");
        assert!(got.iter().all(|g| g.moves.is_empty()), "no move");
        p.is_fresh(&mut app, b, 1, "the old cursor");
        drop((stub, app, rt));
    })
    .unwrap();
}

/// Random changes of window 2 until it has a frame, which goes to RASTER; the frame's size.
fn send(
    app: &mut App,
    b: &saman::Blocking,
    (dice, files): (&mut Dice, &[&Path]),
    (raster, last): (&Raster, &mut Layers),
    said: &mut Vec<&'static str>,
) -> (i32, i32) {
    loop {
        said.push(change(app, b, dice, 2, files));
        while let Some(frame) = app.commit(b) {
            let window = frame.window;
            if window != 2 {
                common::shown(app, window);
                continue;
            }
            keep(last, &frame);
            let size = app.size_px(2).unwrap();
            raster.submit(frame, size);
            common::shown(app, 2);
            return size;
        }
    }
}

/// Random frames that wait behind a busy raster and become one: the picture is the last one's.
#[test]
fn frames_that_wait_become_the_last_ones_picture() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, files) = two_windows(b, &rt, dir.path(), 180);
        let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
        let (mut took, says) = UnixStream::pair().unwrap();
        let (mut open, gate) = UnixStream::pair().unwrap();
        let raster = Raster::start(Held {
            scenes: Scenes::new(BELOW),
            took: says,
            gate,
        })
        .unwrap();
        let mut last = Layers::new();
        let mut dice = Dice(21);
        app.uncommitted(2);
        for round in 0..8 {
            let mut said = Vec::new();
            let mut next = |last: &mut Layers| {
                let from = (&mut dice, &files[..]);
                send(&mut app, b, from, (&raster, last), &mut said)
            };
            let size = next(&mut last);
            took.read_exact(&mut [0u8; 1]).unwrap();
            let first = last.clone();
            let mut end = size;
            for _ in 0..1 + round % 3 {
                end = next(&mut last);
            }
            let what = format!("round {round}, {said:?}");
            let mut picture = || {
                open.write_all(&[1]).unwrap();
                saman::ui::wait_readable(&[raster.wake_fd()]).unwrap();
                raster.composed().remove(0).pixels
            };
            same(&picture(), &whole(&first, 2, size), size.0, &what);
            took.read_exact(&mut [0u8; 1]).unwrap();
            same(&picture(), &whole(&last, 2, end), end.0, &what);
            if round % 4 == 3 {
                // what is still due, and then no layer has an out-of-date scene
                while let Some(frame) = app.commit(b) {
                    keep(&mut last, &frame);
                    common::shown(&mut app, frame.window);
                }
                let size = app.size_px(2).unwrap();
                let (_, full) = fresh(&mut app, b, 2);
                same(&whole(&last, 2, size), &full, size.0, &what);
                // the raster got none of these frames
                app.uncommitted(2);
            }
        }
        raster.end();
        drop((stub, app, rt));
    })
    .unwrap();
}
