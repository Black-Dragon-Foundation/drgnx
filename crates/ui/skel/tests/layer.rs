//! Layers on the compositor (`skel::layer`, `Window`'s layer calls) against the recorder: tiles that scroll without a
//! raster, held buffers never written, viewport crops, corner caps, the layer budget, the fallback without a
//! viewporter, per-window pacing and the nine-slice shadow.
//! test-pattern: real compositor (`ritari`), one recorder per test.

use crate::common::{Recorder, number, sync};
use glitnir::geom::Rect;
use glitnir::layer::{LayerId, LayerKind};
use glitnir::shadow::{NineSlice, ShadowSpec};
use kvardi::Px;
use skel::api::{NHSHELL_ACK_CONTENT, ShellBackend, WindowDesc, WindowId};
use skel::event::ShellEvent;
use skel::layer::caps::caps;
use skel::layer::pace::Pace;
use skel::layer::shadow::FloatShadow;
use skel::layer::tiles::{Tiles, Written};
use skel::shell::{Native, Shell, Window};
use std::time::Duration;
use stund::Instant;

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(Px(x), Px(y), Px(w), Px(h))
}

fn colour(t: mot::Token) -> u32 {
    mot::Theme::builtin()[0].colour(t).to_argb()
}

/// A shell on REC and one mapped window of W x H, its root layer filled with the gap colour.
fn open(b: &saman::Blocking, rec: &Recorder, w: i32, h: i32) -> (Native, WindowId, LayerId) {
    let mut shell = Native::new(rec.open(b));
    let id = window(&mut shell, w, h);
    let root = shell
        .window_mut(id)
        .unwrap()
        .layer(LayerKind::Root, None)
        .unwrap();
    fill_root(&mut shell, id, root, w, h);
    (shell, id, root)
}

/// A window of W x H, its first configure acked (another window's configure is not its own).
fn window(shell: &mut Native, w: i32, h: i32) -> WindowId {
    let id = shell
        .window(&WindowDesc {
            w,
            h,
            title: "t".into(),
            app_id: "drgnx.test".into(),
            flags: 0,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let serial = loop {
        match shell.next_event().map(|r| (r.window, r.event)) {
            Some((on, ShellEvent::Configure(c))) if on == id => break c.serial,
            Some(_) => {}
            None => {
                assert!(Instant::now() < deadline, "no configure");
                stund::sleep_blocking(Duration::from_millis(5));
            }
        }
    };
    shell
        .backend()
        .ack_configure(id, serial, NHSHELL_ACK_CONTENT)
        .unwrap();
    id
}

fn fill_root(shell: &mut Native, id: WindowId, root: LayerId, w: i32, h: i32) {
    let win = shell.window_mut(id).unwrap();
    let (b, buf) = win.buffer(root, w, h).unwrap();
    // SAFETY: the buffer was just handed out and nothing else reads it.
    let (px, _) = unsafe { skel::layer::words(buf) };
    px.fill(colour(mot::Token::Gap));
    win.set_buffer(root, b, &[rect(0, 0, w, h)]).unwrap();
}

/// Fill every exposed band in the editor's colour.
fn fill_exposed(t: &mut Tiles, win: &mut dyn Window) {
    // once, not per pixel: `colour` parses the built-in themes
    let editor = colour(mot::Token::Editor);
    for (l, r) in t.exposed() {
        t.write(win, l, r, &mut |px, stride, d| {
            for y in d.y..d.y + d.h {
                for x in d.x..d.x + d.w {
                    px[y as usize * stride + x as usize] = editor;
                }
            }
        })
        .unwrap();
    }
}

/// The log's commits from SINCE on, one text each (the keys are sorted, so each opens with `{"ack_serial":`).
fn commits(b: &saman::Blocking, rec: &Recorder, since: u64) -> Vec<String> {
    rec.control(b, &format!(r#"{{"cmd":"log","since":{since}}}"#))
        .split("{\"ack_serial\":")
        .skip(1)
        .map(str::to_owned)
        .collect()
}

fn next_seq(b: &saman::Blocking, rec: &Recorder) -> u64 {
    number(
        &rec.control(b, r#"{"cmd":"log","since":4294967295}"#),
        "next",
    )
    .unwrap()
}

/// The subsurface commits of C that damaged something.
fn damaged_subsurfaces(c: &[String]) -> usize {
    c.iter()
        .filter(|c| c.contains("\"role\":\"subsurface\"") && !c.contains("\"damage\":[]"))
        .count()
}

#[test]
fn a_scroll_frame_rasters_nothing() {
    saman::entry(|b| {
        let rec = Recorder::start(b, "kwin");
        let (mut shell, id, root) = open(b, &rec, 800, 600);
        let win = shell.window_mut(id).unwrap();
        let mut t = Tiles::new(win, root, rect(0, 0, 800, 600)).unwrap();
        assert!(!t.exposed().is_empty(), "a new pane has nothing to show");
        fill_exposed(&mut t, win);
        win.commit().unwrap();
        sync(b, shell.backend());
        let (rasters, seq) = (t.rasters(), next_seq(b, &rec));
        assert!(rasters > 0);
        for n in 0..120 {
            let win = shell.window_mut(id).unwrap();
            let work = t.scroll(win, 1).unwrap();
            assert!(work.exposed.is_empty(), "frame {n} exposed a band");
            win.commit().unwrap();
        }
        sync(b, shell.backend());
        assert_eq!(t.top(), 120);
        assert_eq!(t.rasters(), rasters, "a scroll rastered");
        let c = commits(b, &rec, seq);
        assert!(!c.is_empty(), "the scroll committed nothing");
        assert_eq!(damaged_subsurfaces(&c), 0, "a scroll uploaded pixels");
    })
    .unwrap();
}

#[test]
fn a_held_tile_is_copied_never_written() {
    saman::entry(|b| {
        // kwin's profile holds the newest replaced buffer; the shown one is the compositor's until it is replaced
        let rec = Recorder::start(b, "kwin");
        let (mut shell, id, root) = open(b, &rec, 400, 300);
        let win = shell.window_mut(id).unwrap();
        let mut t = Tiles::new(win, root, rect(0, 0, 400, 300)).unwrap();
        fill_exposed(&mut t, win);
        win.commit().unwrap();
        sync(b, shell.backend());
        let bands = t.layers();
        assert!(bands.len() > 2, "the pane has {} bands", bands.len());
        let band = bands[1];
        let new = colour(mot::Token::Accent);
        let win = shell.window_mut(id).unwrap();
        let how = t
            .write(win, band, rect(0, 10, 400, 10), &mut |px, stride, d| {
                for y in d.y..d.y + d.h {
                    for x in d.x..d.x + d.w {
                        px[y as usize * stride + x as usize] = new;
                    }
                }
            })
            .unwrap();
        assert_eq!(how, Written::Copied, "the shown buffer was written");
        win.commit().unwrap();
        sync(b, shell.backend());
        rec.control(b, r#"{"cmd":"release"}"#);
        let w = rec.control(b, r#"{"cmd":"held_buffer_writes","since":0}"#);
        assert!(
            w.contains("\"writes\":[]"),
            "a held buffer was written: {w}"
        );
        let snap = rec.snapshot(b);
        assert_eq!(Recorder::snapshot_pixel(&snap, 50, 15), new);
        assert_eq!(
            Recorder::snapshot_pixel(&snap, 50, 100),
            colour(mot::Token::Editor),
            "the copy lost the band's other rows"
        );
    })
    .unwrap();
}

#[test]
fn opacity_without_alpha_modifier_rerasters() {
    saman::entry(|b2| {
        let mutter = Recorder::start(b2, "mutter");
        let (mut shell, id, root) = open(b2, &mutter, 200, 100);
        let win = shell.window_mut(id).unwrap();
        let l = win.layer(LayerKind::Floating, Some(root)).unwrap();
        assert!(
            !win.set_opacity(l, 0.5),
            "Mutter has no alpha modifier: the caller must raster the opacity"
        );
        let kwin = Recorder::start(b2, "kwin");
        let (mut shell, id, root) = open(b2, &kwin, 200, 100);
        let win = shell.window_mut(id).unwrap();
        let l = win.layer(LayerKind::Floating, Some(root)).unwrap();
        let (b, buf) = win.buffer(l, 50, 50).unwrap();
        // SAFETY: just handed out
        unsafe { skel::layer::words(buf) }
            .0
            .fill(colour(mot::Token::Raised));
        win.set_buffer(l, b, &[rect(0, 0, 50, 50)]).unwrap();
        assert!(win.set_opacity(l, 0.5));
        let seq = next_seq(b2, &kwin);
        win.commit().unwrap();
        sync(b2, shell.backend());
        assert!(
            commits(b2, &kwin, seq)
                .iter()
                .any(|c| c.contains("\"alpha\":0.5") && c.contains("\"role\":\"subsurface\"")),
            "the compositor got no alpha"
        );
    })
    .unwrap();
}

#[test]
fn edge_tiles_are_cropped_by_the_viewport() {
    saman::entry(|b| {
        let rec = Recorder::start(b, "kwin");
        let (mut shell, id, root) = open(b, &rec, 800, 600);
        let win = shell.window_mut(id).unwrap();
        // the pane starts 40 px down, under a strip of chrome
        let mut t = Tiles::new(win, root, rect(0, 40, 800, 500)).unwrap();
        fill_exposed(&mut t, win);
        win.commit().unwrap();
        let seq = next_seq(b, &rec);
        let win = shell.window_mut(id).unwrap();
        t.scroll(win, 100).unwrap();
        win.commit().unwrap();
        sync(b, shell.backend());
        let c = commits(b, &rec, seq);
        // the first band (document rows 0..256) shows rows 100..256 at the pane's top
        assert!(
            c.iter()
                .any(|c| c.contains("\"src\":[0.0,100.0,800.0,156.0]")
                    && c.contains("\"dst\":[800,156]")),
            "no band is cropped at the pane's top: {c:?}"
        );
        // the band that crosses the bottom edge (pane row 500) is cut there
        assert!(
            c.iter().any(|c| c.contains("\"src\":[0.0,0.0,800.0,88.0]")),
            "no band is cropped at the pane's bottom: {c:?}"
        );
    })
    .unwrap();
}

/// Corner pixels of a card over scrolling bands equal the gap colour, at scale S (value120).
fn corners_at(b: &saman::Blocking, scale120: u32) {
    let rec = Recorder::start(b, "kwin");
    if scale120 != 120 {
        rec.control(b, &format!(r#"{{"cmd":"scale","value120":{scale120}}}"#));
    }
    let s = scale120 as i32 / 120;
    let (mut shell, id, root) = open(b, &rec, 400 * s, 300 * s);
    let card = rect(20 * s, 20 * s, 300 * s, 200 * s);
    let win = shell.window_mut(id).unwrap();
    let mut t = Tiles::new(win, root, card).unwrap();
    fill_exposed(&mut t, win);
    caps(win, root, card, 8 * s, &mot::Theme::builtin()[0]).unwrap();
    win.commit().unwrap();
    sync(b, shell.backend());
    for round in 0..2 {
        let snap = rec.snapshot(b);
        let (x0, y0) = (card.x as usize, card.y as usize);
        let (x1, y1) = (
            (card.x + card.w - 1) as usize,
            (card.y + card.h - 1) as usize,
        );
        for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
            assert_eq!(
                Recorder::snapshot_pixel(&snap, x, y),
                colour(mot::Token::Gap),
                "corner ({x}, {y}) at scale {scale120}, round {round}"
            );
        }
        assert_eq!(
            Recorder::snapshot_pixel(&snap, x0 + 150, y0 + 100),
            colour(mot::Token::Editor)
        );
        let win = shell.window_mut(id).unwrap();
        t.scroll(win, 30 * s).unwrap();
        fill_exposed(&mut t, win);
        win.commit().unwrap();
        sync(b, shell.backend());
    }
}

#[test]
fn text_scrolls_under_rounded_corners() {
    saman::entry(|b| {
        corners_at(b, 120);
        corners_at(b, 240);
    })
    .unwrap();
}

#[test]
fn the_25th_layer_merges_into_its_parent() {
    saman::entry(|b| {
        let rec = Recorder::start(b, "kwin");
        let (mut shell, id, root) = open(b, &rec, 400, 300);
        let win = shell.window_mut(id).unwrap();
        let mut kids = Vec::new();
        for _ in 0..23 {
            kids.push(win.layer(LayerKind::Content, Some(root)).unwrap());
        }
        assert_eq!(win.os_layers(), 24);
        // every layer moves but the sixth
        for step in 1..=3 {
            for (n, l) in kids.iter().enumerate() {
                if n != 5 {
                    win.set_position(*l, step * 2, n as i32).unwrap();
                }
            }
            win.commit().unwrap();
        }
        let extra = win.layer(LayerKind::Content, Some(root)).unwrap();
        assert_eq!(win.os_layers(), 24, "a 25th OS layer");
        assert_eq!(
            win.merged_into(kids[5]),
            Some(root),
            "the still layer did not merge"
        );
        assert_eq!(win.merged_into(extra), None);
        win.commit().unwrap();
        sync(b, shell.backend());
        assert_eq!(rec.surfaces(b, "subsurface"), 23);
    })
    .unwrap();
}

#[test]
fn no_viewporter_falls_back_to_one_surface() {
    saman::entry(|b| {
        let rec = Recorder::start(b, "no-viewporter");
        let (mut shell, id, root) = open(b, &rec, 400, 300);
        let win = shell.window_mut(id).unwrap();
        assert!(!win.can_layer());
        let t = Tiles::new(win, root, rect(0, 0, 400, 300)).unwrap();
        assert!(t.single(), "tiles without a viewporter");
        assert!(t.layers().is_empty());
        win.commit().unwrap();
        sync(b, shell.backend());
        assert_eq!(rec.surfaces(b, "subsurface"), 0);
    })
    .unwrap();
}

#[test]
fn two_windows_pace_independently() {
    saman::entry(|b| {
        let rec = Recorder::start_clock(b, "kwin", "manual");
        for (name, mhz) in [("slow", 60_000), ("fast", 120_000)] {
            let r = rec.control(b, &format!(
            r#"{{"cmd":"output","op":"add","name":"{name}","size":[800,600],"refresh_mhz":{mhz}}}"#
        ));
            assert!(r.contains("\"ok\":true"), "{r}");
        }
        let mut shell = Native::new(rec.open(b));
        let mut wins = Vec::new();
        for out in ["slow", "fast"] {
            let id = window(&mut shell, 200, 100);
            let root = shell
                .window_mut(id)
                .unwrap()
                .layer(LayerKind::Root, None)
                .unwrap();
            fill_root(&mut shell, id, root, 200, 100);
            shell.window_mut(id).unwrap().commit().unwrap();
            sync(b, shell.backend());
            let r = rec.control_ok(
                b,
                &format!(r#"{{"cmd":"output","op":"enter","name":"{out}","surface":"toplevel"}}"#),
            );
            assert!(r.contains("\"ok\":true"), "{r}");
            wins.push((id, root));
        }
        let mut pace = Pace::default();
        for _ in 0..1000 {
            rec.present(b, 1_000_000);
            sync(b, shell.backend());
            while let Some(r) = shell.next_event() {
                if pace.on_record(&r, |w| shell.backend().window_ready(w).unwrap_or(0))
                    && let Some(&(id, root)) = wins.iter().find(|(w, _)| *w == r.window)
                {
                    fill_root(&mut shell, id, root, 200, 100);
                    shell.window_mut(id).unwrap().commit().unwrap();
                }
            }
            sync(b, shell.backend());
        }
        let (slow, fast) = (pace.frames(wins[0].0), pace.frames(wins[1].0));
        assert!(
            slow.abs_diff(60) <= 1,
            "the 60 Hz window drew {slow} frames"
        );
        assert!(
            fast.abs_diff(120) <= 1,
            "the 120 Hz window drew {fast} frames"
        );
    })
    .unwrap();
}

#[test]
fn the_scene_tree_and_the_publish_path_are_gone() {
    saman::entry(|b| {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for gone in [
            "ui/glitnir/src/scene.rs",
            "ui/glitnir/src/history.rs",
            "ui/glitnir/src/status.rs",
            "ui/skel/src/wayland/publish.rs",
            "ui/skel/src/wayland/presenter.rs",
        ] {
            assert!(
                !eitri::fs::present(b, root.join(gone)),
                "{gone} is still in the tree"
            );
        }
        let manifest = eitri::read_string(b, &root.join("ui/glitnir/Cargo.toml"), 1 << 20).unwrap();
        assert!(
            !manifest.lines().any(|l| l.trim_start().starts_with("sja")),
            "glitnir depends on sja"
        );
    })
    .unwrap();
}

#[test]
fn os_layers_are_made_again_after_a_reconnect() {
    saman::entry(|b2| {
        let rec = Recorder::start(b2, "kwin");
        let mut shell = Native::new(rec.open(b2));
        shell.backend().set_reconnect(true).unwrap();
        let id = window(&mut shell, 400, 300);
        let win = shell.window_mut(id).unwrap();
        let root = win.layer(LayerKind::Root, None).unwrap();
        fill_root(&mut shell, id, root, 400, 300);
        let win = shell.window_mut(id).unwrap();
        let l = win.layer(LayerKind::Floating, Some(root)).unwrap();
        let (b, buf) = win.buffer(l, 40, 30).unwrap();
        // SAFETY: the buffer was just handed out and nothing else reads it.
        let (px, _) = unsafe { skel::layer::words(buf) };
        px.fill(colour(mot::Token::Raised));
        win.set_buffer(l, b, &[rect(0, 0, 40, 30)]).unwrap();
        win.set_position(l, 20, 10).unwrap();
        win.commit().unwrap();
        sync(b2, shell.backend());
        assert_eq!(rec.surfaces(b2, "subsurface"), 1);
        let at = "\"position\":[20,10]";
        assert!(rec.control(b2, r#"{"cmd":"tree"}"#).contains(at));
        let r = rec.control(b2, r#"{"cmd":"restart","mode":"keep-socket"}"#);
        assert!(r.contains("\"ok\":true"), "{r}");
        // the loss, the reconnect the host's backoff drives, and the new configure, through the shell's own events
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut serial = None;
        let mut reconnected = false;
        while serial.is_none() {
            assert!(Instant::now() < deadline, "never reconnected");
            if !reconnected && shell.backend().connection_state() != skel::api::ConnectionState::Up
            {
                reconnected = shell.backend().reconnect(50).is_ok();
            }
            match shell.next_event().map(|r| (r.window, r.event)) {
                Some((on, ShellEvent::Configure(c))) if on == id && reconnected => {
                    serial = Some(c.serial)
                }
                Some(_) => {}
                None => stund::sleep_blocking(Duration::from_millis(5)),
            }
        }
        shell
            .backend()
            .ack_configure(id, serial.unwrap(), NHSHELL_ACK_CONTENT)
            .unwrap();
        let seq = next_seq(b2, &rec);
        fill_root(&mut shell, id, root, 400, 300);
        shell.window_mut(id).unwrap().commit().unwrap();
        sync(b2, shell.backend());
        assert_eq!(
            rec.surfaces(b2, "subsurface"),
            1,
            "the layer was not made again"
        );
        assert_eq!(
            damaged_subsurfaces(&commits(b2, &rec, seq)),
            1,
            "the layer's buffer was not shown again"
        );
        assert!(
            rec.control(b2, r#"{"cmd":"tree"}"#).contains(at),
            "the layer's position was not sent again"
        );
    })
    .unwrap();
}

#[test]
fn a_floating_layers_shadow_is_drawn_once_and_stretched() {
    saman::entry(|b| {
        let rec = Recorder::start(b, "kwin");
        let (mut shell, id, root) = open(b, &rec, 800, 600);
        let spec = ShadowSpec {
            radius: 8.0,
            blur: 24.0,
            spread: 0.0,
            colour: colour(mot::Token::ShPop),
            scale: 1.0,
        };
        let win = shell.window_mut(id).unwrap();
        let mut s =
            FloatShadow::new(win, root, NineSlice::new(&spec), rect(100, 100, 300, 200)).unwrap();
        win.commit().unwrap();
        sync(b, shell.backend());
        let drawn = s.rastered_px();
        assert!(drawn > 0, "the shadow was never drawn");
        assert_eq!(s.layers().len(), 8);
        let seq = next_seq(b, &rec);
        let win = shell.window_mut(id).unwrap();
        s.resize(win, rect(100, 100, 360, 260)).unwrap();
        win.commit().unwrap();
        sync(b, shell.backend());
        assert_eq!(s.rastered_px(), drawn, "a resize rastered the shadow");
        let c = commits(b, &rec, seq);
        assert_eq!(damaged_subsurfaces(&c), 0, "a resize uploaded pixels");
        assert!(
            c.iter().any(|c| c.contains("\"dst\":[")),
            "no slice was stretched"
        );
    })
    .unwrap();
}

#[test]
fn a_commit_says_whether_a_frame_done_follows() {
    saman::entry(|b| {
        let rec = Recorder::start(b, "mutter");
        let (mut shell, id, root) = open(b, &rec, 200, 100);
        let win = shell.window_mut(id).unwrap();
        assert!(
            win.commit().unwrap(),
            "a commit with damage asks for a frame"
        );
        assert!(!win.commit().unwrap(), "a commit of nothing asks for none");
        // a second frame, so that the first buffer is free and has an age
        fill_root(&mut shell, id, root, 200, 100);
        assert!(shell.window_mut(id).unwrap().commit().unwrap());
        sync(b, shell.backend());
        let win = shell.window_mut(id).unwrap();
        let (buf, pixels) = win.buffer(root, 200, 100).unwrap();
        assert!(pixels.age > 0, "a buffer that was shown before");
        win.set_buffer(root, buf, &[]).unwrap();
        assert!(
            !win.commit().unwrap(),
            "a commit with no damage asks for none"
        );
    })
    .unwrap();
}
