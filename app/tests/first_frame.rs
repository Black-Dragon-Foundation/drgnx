//! The first visible frame: the live window draws its cards and the chrome through the app's own frame path
//! (`App::commit`, the window's documents), the same function `drgnx scene` draws with.
//! test-pattern: the `App` rows drive the app with records and read the frame it commits; the `live_frame_path` rows run
//! the editor's binary against `ritari` (nh-recorder) and read the output's pixels with its `snapshot` command.

use drgnx::frame::{App, Changed};
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerKind};
use glitnir::prim::Prim;
use kvardi::Scale;
use mot::{Theme, Token};
use skel::event::{ConfigureEv, FrameDoneEv, Record, ShellEvent};

const W: u64 = 7;

fn theme(name: &str) -> Theme {
    Theme::builtin()
        .into_iter()
        .find(|t| t.name() == name)
        .unwrap()
}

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

fn frame_done() -> Record {
    Record::new(ShellEvent::FrameDone(FrameDoneEv::default()), W, 0)
}

/// An app with one window of SIZE (logical px, scale 1) that has drawn its first frame and seen it shown.
fn shown(b: &saman::Blocking, size: (i32, i32)) -> App {
    let mut app = App::new(b).unwrap();
    app.add_window(W, size, 120);
    assert_eq!(app.step(configure(1, size)).unwrap(), Changed::Redraw);
    assert!(app.commit(b).is_some(), "the first frame");
    app.step(frame_done()).unwrap();
    app
}

/// Every primitive of the content layer's committed scene in FRAME (none when the layer kept its last scene).
fn prims(f: &Frame) -> Vec<Prim> {
    f.layers
        .iter()
        .filter(|l| l.kind == LayerKind::Content)
        .filter_map(|l| l.scene.as_ref())
        .flat_map(|s| s.layers.iter())
        .flat_map(|p| p.prims.iter().cloned())
        .collect()
}

/// The damage of every layer of FRAME.
fn damage(f: &Frame) -> Vec<Rect> {
    f.layers.iter().flat_map(|l| l.damage.clone()).collect()
}

#[test]
fn a_resize_redraws_the_cards_at_the_new_size() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        // the docks have cards only with a project
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("orchard");
        eitri::fs::create_dir(b, &project).unwrap();
        app.open_path(b, &project).unwrap();
        app.commit(b);
        app.step(frame_done()).unwrap();
        let before = app.commits;
        assert_eq!(
            app.step(configure(2, (1000, 700))).unwrap(),
            Changed::Redraw
        );
        app.commit(b).expect("a frame for the new size");
        let cards = app.cards(W);
        // at 1000 px both docks fold (the fold table): the editor and the right dock's strip are left
        assert_eq!(cards.len(), 2, "the editor and the agent's strip");
        // the right card's right edge is a gap from the window's new right edge
        let right = cards[1];
        assert_eq!(right.x.0 + right.w.0, 1000.0 - 6.0);
        assert_eq!(app.commits, before + 1, "one frame for the resize");
        assert!(app.commit(b).is_none());
    })
    .unwrap();
}

#[test]
fn a_theme_change_redraws_the_live_window_at_once() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        app.settings()
            .set_override(b, "ui.theme", serde_json::json!("light"), None, "test")
            .unwrap();
        assert_eq!(app.poll_settings().unwrap(), Changed::Redraw);
        let f = app.commit(b).expect("a frame for the new theme");
        assert!(
            damage(&f).iter().map(Rect::area).sum::<u64>() > 0,
            "no damage"
        );
        // the window is drawn again on the light theme's gap (the dark one's differs)
        let gap = |name: &str| theme(name).colour(Token::Gap).to_argb();
        assert_ne!(gap("light"), gap("dark"));
        let fills: Vec<u32> = prims(&f)
            .into_iter()
            .filter_map(|p| match p {
                Prim::Quad { fill, .. } => Some(fill),
                _ => None,
            })
            .collect();
        assert!(
            fills.contains(&gap("light")),
            "the gap is not the light theme's"
        );
        assert!(
            !fills.contains(&gap("dark")),
            "the gap is still the dark theme's"
        );
    })
    .unwrap();
}

#[test]
fn an_unchanged_window_commits_no_frame() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        assert_eq!(app.step(frame_done()).unwrap(), Changed::Nothing);
        assert!(app.commit(b).is_none());
        // the next real change (a project opens) damages its own bounds, not the whole window: the title, the left
        // dock, which shows the project's Explorer, and the editor card, where the start page was
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("orchard");
        eitri::fs::create_dir(b, &project).unwrap();
        assert_eq!(app.open_path(b, &project).unwrap(), Changed::Redraw);
        let f = app.commit(b).expect("a frame for the new title");
        let damage = &damage(&f);
        assert!(!damage.is_empty(), "the title changed: no damage");
        let title_h = theme("dark")
            .metric(Token::TitleH)
            .to_px(&Scale::default())
            .0;
        let dock = app.cards(W)[0];
        let (dock_x, dock_w) = (dock.x.0 as i32, dock.w.0 as i32);
        let editor = app.cards(W)[1];
        let agent = app.cards(W)[2];
        let (ag_x, ag_w) = (agent.x.0 as i32, agent.w.0 as i32);
        let (ed_x, ed_w) = (editor.x.0 as i32, editor.w.0 as i32);
        for r in damage {
            let in_title = r.y >= 0 && r.y + r.h <= title_h && r.area() < 1440 * title_h as u64;
            let in_dock =
                r.x >= dock_x && r.x + r.w <= dock_x + dock_w && r.area() < (dock_w as u64) * 900;
            let in_editor =
                r.x >= ed_x && r.x + r.w <= ed_x + ed_w && r.area() < (ed_w as u64) * 900;
            let in_agent =
                r.x >= ag_x && r.x + r.w <= ag_x + ag_w && r.area() < (ag_w as u64) * 900;
            assert!(
                in_title || in_dock || in_editor || in_agent,
                "damage {r:?} is outside the title row, the docks and the editor card {editor:?}"
            );
        }
    })
    .unwrap();
}

/// The scene `drgnx scene window-dark` draws at scale M: its pixels.
fn scene_px(b: &saman::Blocking, m: u32) -> Vec<u32> {
    drgnx::scene::render(b, "window-dark", m, None).unwrap().px
}

mod live_frame_path {
    use super::*;
    use std::ffi::OsStr;
    use std::io::{BufRead, BufReader, Write};
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    use stund::Instant;

    /// The wait that only ends a hung run: what a test waits on is an event, and a passing run never reaches this.
    const HANG: Duration = Duration::from_secs(60);

    /// A recorder (nh-recorder) on a manual clock with one output of `w` x `h` device px at `scale120`.
    struct Recorder {
        _child: raun::proc::TestChild,
        dir: tempfile::TempDir,
    }

    impl Recorder {
        fn start(w: i32, h: i32, scale120: u32) -> Recorder {
            let bin = stig::var_os("NH_RECORDER")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/nh-recorder")
                });
            let dir = tempfile::tempdir().unwrap();
            let profile = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../crates/ui/ritari/profiles/mutter.json");
            let control = dir.path().join("control");
            let output = format!("{w}x{h}@{scale120}");
            let mut child = raun::proc::TestChild::start(
                &bin,
                &[
                    "--socket".as_ref(),
                    "wl".as_ref(),
                    "--clock".as_ref(),
                    "manual".as_ref(),
                    "--control".as_ref(),
                    control.as_ref(),
                    "--profile".as_ref(),
                    profile.as_ref(),
                    "--output".as_ref(),
                    output.as_ref(),
                ],
                &[(stig::SYSTEM_RUNTIME_VAR, dir.path().as_os_str())],
            )
            .expect("spawn nh-recorder");
            assert_eq!(child.read_line().unwrap(), "READY\n");
            Recorder { _child: child, dir }
        }

        fn control(&self, b: &saman::Blocking, req: &str) -> String {
            let mut s = eitri::socket::connect_unix(b, self.dir.path().join("control")).unwrap();
            writeln!(s, "{req}").unwrap();
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).unwrap();
            assert!(line.contains("\"ok\":true"), "{req}: {line}");
            line
        }

        /// The toplevel commits that attached a buffer, so far.
        fn buffer_commits(&self, b: &saman::Blocking) -> Vec<serde_json::Value> {
            let mut log: serde_json::Value =
                serde_json::from_str(&self.control(b, r#"{"cmd":"log"}"#)).unwrap();
            let serde_json::Value::Array(all) = log["commits"].take() else {
                panic!("a log without commits");
            };
            all.into_iter()
                .filter(|c| c["role"] == "toplevel" && !c["buffer"].is_null())
                .collect()
        }

        /// Wait until `n` toplevel commits with a buffer are in the log: the recorder answers when the n-th is there (its
        /// `wait`), so how long the editor takes to start is the machine's, not a deadline of the test. `HANG` only ends
        /// a run whose editor never starts.
        fn wait_first_commit(&self, b: &saman::Blocking) {
            let reply = self.ask(
                b,
                &format!(
                    r#"{{"cmd":"wait","for":"commits","n":1,"timeout_ms":{}}}"#,
                    HANG.as_millis()
                ),
            );
            assert!(
                reply.contains("\"ok\":true"),
                "the editor never committed a frame: {reply}"
            );
        }

        /// One request and its reply line, whatever the reply says.
        fn ask(&self, b: &saman::Blocking, req: &str) -> String {
            let mut s = eitri::socket::connect_unix(b, self.dir.path().join("control")).unwrap();
            writeln!(s, "{req}").unwrap();
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).unwrap();
            line
        }

        /// The toplevel commit that acked configure SERIAL: the frame the editor drew for the configure it was sent, which
        /// holds the whole scene for its size (a commit of the right size that came earlier does not prove it). The
        /// recorder's display presents on a manual clock, so each round presents one frame and waits for the ack on the
        /// recorder's own `wait` (an event); `HANG` only ends a run that never answers.
        fn wait_ack(&self, b: &saman::Blocking, serial: u64) -> serde_json::Value {
            let deadline = Instant::now() + HANG;
            let seq = loop {
                self.control(b, r#"{"cmd":"present","advance_ns":16666667}"#);
                let reply: serde_json::Value = serde_json::from_str(&self.ask(
                    b,
                    &format!(r#"{{"cmd":"wait","for":"ack","serial":{serial},"timeout_ms":50}}"#),
                ))
                .unwrap();
                if reply["ok"] == true {
                    break reply["seq"].as_u64().expect("the ack commit's seq");
                }
                assert!(
                    Instant::now() < deadline,
                    "the editor never drew the frame for configure {serial}: {reply}"
                );
            };
            self.buffer_commits(b)
                .into_iter()
                .find(|c| c["seq"].as_u64() == Some(seq))
                .expect("the ack commit is in the log")
        }

        /// The output's pixels now: premultiplied ARGB, rows packed.
        fn snapshot(&self, b: &saman::Blocking) -> Vec<u32> {
            let path = self.dir.path().join("snap.bgra");
            self.control(
                b,
                &format!(
                    r#"{{"cmd":"snapshot","path":"{}","format":"bgra"}}"#,
                    path.display()
                ),
            );
            eitri::fs::read(b, &path)
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| u32::from_le_bytes(*p))
                .collect()
        }
    }

    /// The editor on REC with a temporary HOME, a 1440 x 900 window, opened on PATH when given; its last frame's
    /// commit once it is `1440·M` x `900·M` device px, and the output's pixels then.
    fn live(b: &saman::Blocking, m: u32, path: Option<&Path>) -> (serde_json::Value, Vec<u32>) {
        let (w, h) = (1440 * m as i32, 900 * m as i32);
        let rec = Recorder::start(w, h, 120 * m);
        let home = tempfile::tempdir().unwrap();
        let display = rec.dir.path().join("wl");
        let env: [(&str, &OsStr); 2] = [
            (stig::HOME_VAR, home.path().as_os_str()),
            ("WAYLAND_DISPLAY", display.as_os_str()),
        ];
        let mut args: Vec<&OsStr> = vec![OsStr::new("--no-ensure")];
        if let Some(p) = path {
            args.push(p.as_os_str());
        }
        let ed = raun::proc::TestChild::start(
            Path::new(env!("CARGO_BIN_EXE_drgnx-editor")),
            &args,
            &env,
        )
        .expect("spawn drgnx");
        rec.wait_first_commit(b);
        let sent = rec.control(
            b,
            r#"{"cmd":"configure","surface":"focused","size":[1440,900],"states":[]}"#,
        );
        let serial = serde_json::from_str::<serde_json::Value>(&sent).unwrap()["serial"]
            .as_u64()
            .expect("the configure's serial");
        let commit = rec.wait_ack(b, serial);
        assert_eq!(
            commit["buffer"]["w"],
            i64::from(w),
            "the frame for the configure has the output's width"
        );
        assert_eq!(
            commit["buffer"]["h"],
            i64::from(h),
            "the frame for the configure has the output's height"
        );
        let px = rec.snapshot(b);
        drop(ed);
        (commit, px)
    }

    #[test]
    fn the_live_frame_path_shows_three_cards_on_the_gap() {
        saman::entry(|b| {
            let dark = theme("dark");
            let (panel, gap) = (
                dark.colour(Token::Panel).to_argb(),
                dark.colour(Token::Gap).to_argb(),
            );
            for m in [1u32, 2] {
                let s = Scale {
                    output: m as f32,
                    ..Scale::default()
                };
                let (w, h) = (1440 * m as i32, 900 * m as i32);
                let (_, px) = live(b, m, None);
                assert_eq!(px.len(), (w * h) as usize, "s{m}: the output's size");
                let at = |x: i64, y: i64| px[(y * i64::from(w) + x) as usize];
                // the cards of the scene (the same documents draw the live window)
                let facts = drgnx::scene::render(b, "window-dark", m, None)
                    .unwrap()
                    .facts;
                let all = facts["cards"].as_array().unwrap();
                assert_eq!(all.len(), 3, "s{m}: three cards");
                let n = |c: &serde_json::Value, k: &str| c[k].as_i64().unwrap();
                for c in all {
                    let (x, y, cw, ch) = (n(c, "x"), n(c, "y"), n(c, "w"), n(c, "h"));
                    // a card's lower part holds nothing but its surface
                    assert_eq!(
                        at(x + cw / 2, y + ch - 24),
                        panel,
                        "s{m}: card {}'s surface is not the panel colour",
                        c["name"]
                    );
                    // the corner is rounded (radius 10 lp): its outermost pixel is not the card's
                    assert_ne!(
                        at(x, y),
                        panel,
                        "s{m}: card {}'s corner is square",
                        c["name"]
                    );
                }
                // between the cards: not a card (the gap, under the cards' soft shadow)
                let (ex, ed) = (&all[0], &all[1]);
                assert_eq!(ex["name"], "explorer");
                let right = n(ex, "x") + n(ex, "w");
                let mid = (
                    right + (n(ed, "x") - right) / 2,
                    n(ex, "y") + n(ex, "h") / 2,
                );
                assert_ne!(at(mid.0, mid.1), panel, "s{m}: no gap between the cards");
                // the title row between the project's name and the search box, far from the cards' shadows: the gap colour
                let title_h = dark.metric(Token::TitleH).to_px(&s).0;
                assert_eq!(
                    at(i64::from(330 * m), i64::from(title_h / 2)),
                    gap,
                    "s{m}: the title row is not on the gap"
                );
            }
        })
        .unwrap();
    }

    #[test]
    fn the_live_frame_path_equals_the_scene() {
        saman::entry(|b2| {
            for m in [1u32, 2] {
                let (_, px) = live(b2, m, None);
                let scene = scene_px(b2, m);
                assert_eq!(px.len(), scene.len(), "s{m}: sizes differ");
                // all but the status bar: its hub segment tells the link's state, with a retry time that differs by the
                // moment of the frame. The scene's editor dials a hub that is not there, as the live one does, so the
                // start page's hub line is the same text in both
                let s = Scale {
                    output: m as f32,
                    ..Scale::default()
                };
                let status_h = kvardi::Lp(24.0).to_px(&s).0 as usize;
                let above = px.len() - 1440 * m as usize * status_h;
                let diff = px[..above]
                    .iter()
                    .zip(&scene[..above])
                    .filter(|(a, b)| a != b)
                    .count();
                assert_eq!(
                    diff, 0,
                    "s{m}: {diff} pixels of the live window differ from the scene"
                );
            }
        })
        .unwrap();
    }

    #[test]
    fn the_title_row_shows_the_project_name() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().join("orchard");
            eitri::fs::create_dir(b, &project).unwrap();
            let (commit, px) = live(b, 1, Some(&project));
            assert_eq!(commit["title"], "orchard", "the window's title");
            let dark = theme("dark");
            let gap = dark.colour(Token::Gap).to_argb();
            let s = Scale::default();
            let title_h = dark.metric(Token::TitleH).to_px(&s).0;
            // the project's mark and name: in the title row's left run (above the reach of the cards' shadows), from the
            // row's 14 px of room, and nowhere left of it
            let lit: Vec<(i32, i32)> = (0..title_h - 12)
                .flat_map(|y| (0..320).map(move |x| (x, y)))
                .filter(|&(x, y)| px[(y * 1440 + x) as usize] != gap)
                .collect();
            assert!(
                lit.len() > 20,
                "no mark or text in the title row: {} pixels",
                lit.len()
            );
            assert!(
                lit.iter().all(|&(x, _)| x >= 13),
                "title pixels left of the row's room: {:?}",
                lit.iter().map(|p| p.0).min()
            );
        })
        .unwrap();
    }
}
