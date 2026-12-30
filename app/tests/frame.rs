//! The app loop and its frames. The unit rows drive [`drgnx::frame::App`] with records; the `window` rows run the
//! editor's binary against `ritari` (nh-recorder) with a temporary HOME and read the compositor's commit log.

use drgnx::frame::{App, Changed};
use skel::event::{ConfigureEv, FrameDoneEv, NHSHELL_STATE_SUSPENDED, Record, ShellEvent};

const W: u64 = 7;

fn configure(serial: u32, states: u32) -> Record {
    Record::new(
        ShellEvent::Configure(ConfigureEv {
            w: 640,
            h: 480,
            states,
            serial,
        }),
        W,
        0,
    )
}

fn frame_done() -> Record {
    Record::new(ShellEvent::FrameDone(FrameDoneEv::default()), W, 0)
}

/// An app with one window that has drawn its first frame and seen it shown.
fn shown(b: &saman::Blocking) -> App {
    let mut app = App::new(b).unwrap();
    app.add_window(W, (1024, 768), 120);
    assert!(app.step(configure(1, 0)).unwrap().redraws());
    assert!(app.commit(b).is_some());
    crate::common::shown(&mut app, W);
    app
}

#[test]
fn a_frame_done_without_a_change_commits_nothing() {
    saman::entry(|b| {
        let mut app = shown(b);
        for _ in 0..50 {
            assert_eq!(app.step(frame_done()).unwrap(), Changed::Nothing);
            assert!(app.commit(b).is_none());
        }
        assert_eq!(app.commits, 1);
    })
    .unwrap();
}

#[test]
fn a_frame_waits_for_the_last_one_to_be_shown() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (1024, 768), 120);
        app.step(configure(1, 0)).unwrap();
        let f = app.commit(b).unwrap();
        assert_eq!(f.window, W);
        assert_eq!(f.layers.len(), 1);
        // a new size before the compositor showed the first frame: drawn after it
        app.step(Record::new(
            ShellEvent::Configure(ConfigureEv {
                w: 800,
                h: 600,
                states: 0,
                serial: 2,
            }),
            W,
            0,
        ))
        .unwrap();
        assert!(app.commit(b).is_none());
        crate::common::shown(&mut app, W);
        assert!(app.commit(b).is_some());
        assert_eq!(app.commits, 2);
    })
    .unwrap();
}

#[test]
fn a_commit_with_no_frame_to_follow_frees_only_its_own_window() {
    saman::entry(|b| {
        const OTHER: u64 = 8;
        let mut app = App::new(b).unwrap();
        for id in [W, OTHER] {
            app.add_window(id, (640, 480), 120);
            crate::common::configure(&mut app, id, (640, 480));
        }
        let first: Vec<u64> = std::iter::from_fn(|| app.commit(b).map(|f| f.window)).collect();
        assert_eq!(first.len(), 2, "both windows' first frames");
        app.committed(W, false);
        assert!(
            !app.frame_in_flight(W),
            "a commit with no callback waits for none"
        );
        assert!(app.frame_in_flight(OTHER), "the other window still waits");
        app.step(configure(2, 0)).unwrap();
        assert_eq!(app.commit(b).map(|f| f.window), Some(W), "it draws again");
        app.committed(W, true);
        assert!(app.frame_in_flight(W), "a commit that asked waits");
    })
    .unwrap();
}

/// A `FRAME_READY` of window `W`: the shell's pacer says that the frame callback came.
fn frame_ready() -> Record {
    Record::new(ShellEvent::FrameReady, W, 0)
}

#[test]
fn a_window_waits_for_the_callback_of_its_frame_and_not_for_its_feedback() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (1024, 768), 120);
        app.step(configure(1, 0)).unwrap();
        app.commit(b).expect("the first frame");
        // a pacer's record taken while the raster composes frees nothing
        app.step(frame_ready()).unwrap();
        assert!(app.frame_in_flight(W), "the frame is not committed yet");
        app.committed(W, true);
        app.step(frame_done()).unwrap();
        assert!(
            app.frame_in_flight(W),
            "a presented feedback frees no window"
        );
        app.step(frame_ready()).unwrap();
        assert!(!app.frame_in_flight(W), "the frame callback does");
    })
    .unwrap();
}

#[test]
fn a_window_is_free_again_once_the_display_reconnected() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (1024, 768), 120);
        app.step(configure(1, 0)).unwrap();
        app.commit(b).expect("the first frame");
        app.committed(W, true);
        // the old compositor's callback never comes, and the new one never sent the old surface's configure
        app.step(Record::new(ShellEvent::Reconnected, 0, 0))
            .unwrap();
        assert!(!app.frame_in_flight(W));
        assert_eq!(app.take_ack(W), None, "no ack of the old surface");
    })
    .unwrap();
}

#[test]
fn a_frame_acks_the_configure_that_it_was_drawn_for() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (1024, 768), 120);
        app.step(configure(1, 0)).unwrap();
        app.commit(b).expect("the first frame");
        // a configure that arrives while the raster composes is the next frame's
        app.step(configure(2, 0)).unwrap();
        assert_eq!(app.take_ack(W), Some(1), "the picture's own configure");
        crate::common::shown(&mut app, W);
        app.commit(b).expect("a frame for the new configure");
        assert_eq!(app.take_ack(W), Some(2));
    })
    .unwrap();
}

#[test]
fn a_suspended_window_commits_nothing() {
    saman::entry(|b| {
        let mut app = shown(b);
        app.step(configure(2, NHSHELL_STATE_SUSPENDED)).unwrap();
        assert!(app.commit(b).is_none());
        app.step(configure(3, 0)).unwrap();
        assert!(app.commit(b).is_some());
    })
    .unwrap();
}

mod window {
    use crate::common::live::{HANG, Watched, ask};
    use std::ffi::OsStr;
    use std::io::BufRead as _;
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    use stund::Instant;

    /// A recorder (nh-recorder) on a manual clock (frames only on `present`), or on its own clock, which answers each
    /// frame at its next tick as a real compositor does.
    struct Recorder {
        /// Killed when the recorder is dropped.
        _child: raun::proc::TestChild,
        dir: tempfile::TempDir,
        control: PathBuf,
    }

    impl Recorder {
        /// On a manual clock.
        fn start(profile: &str) -> Recorder {
            Recorder::start_on(profile, "manual")
        }

        /// On its own clock: a row that needs every frame shown waits for events only, and presents nothing by hand. A
        /// commit that asked for no frame callback gets none, on this clock too.
        fn start_auto(profile: &str) -> Recorder {
            Recorder::start_on(profile, "auto")
        }

        fn start_on(profile: &str, clock: &str) -> Recorder {
            let bin = stig::var_os("NH_RECORDER")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/nh-recorder")
                });
            let dir = tempfile::tempdir().unwrap();
            let profile = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../crates/ui/ritari/profiles")
                .join(format!("{profile}.json"));
            let control = dir.path().join("control");
            let mut child = raun::proc::TestChild::start(
                &bin,
                &[
                    "--socket".as_ref(),
                    "wl".as_ref(),
                    "--clock".as_ref(),
                    clock.as_ref(),
                    "--control".as_ref(),
                    control.as_ref(),
                    "--profile".as_ref(),
                    profile.as_ref(),
                ],
                &[(stig::SYSTEM_RUNTIME_VAR, dir.path().as_os_str())],
            )
            .expect("spawn nh-recorder");
            assert_eq!(child.read_line().unwrap(), "READY\n");
            Recorder {
                _child: child,
                dir,
                control,
            }
        }

        /// The editor ED on this recorder, with its HOME, for the waits.
        fn on<'a>(&'a self, ed: &'a raun::proc::TestChild, home: &'a Path) -> Watched<'a> {
            Watched {
                control: &self.control,
                ed,
                home,
            }
        }

        fn control(&self, b: &saman::Blocking, req: &str) -> String {
            let line = ask(b, &self.control, req).unwrap();
            assert!(line.contains("\"ok\":true"), "{req}: {line}");
            line
        }

        /// Every toplevel commit so far, as the log has it.
        fn toplevel_commits(&self, b: &saman::Blocking) -> Vec<serde_json::Value> {
            let mut log: serde_json::Value =
                serde_json::from_str(&self.control(b, r#"{"cmd":"log"}"#)).unwrap();
            let serde_json::Value::Array(all) = log["commits"].take() else {
                panic!("a log without commits");
            };
            all.into_iter()
                .filter(|c| c["role"] == "toplevel")
                .collect()
        }
    }

    /// The serial a `configure` reply carries.
    fn serial(reply: &str) -> u64 {
        let v: serde_json::Value = serde_json::from_str(reply).unwrap();
        v["serial"].as_u64().expect("a serial")
    }

    /// The editor's binary on `rec`, with HOME `home` and the extra environment `env`.
    fn editor(
        rec: &Recorder,
        home: &Path,
        env: &[(&str, &OsStr)],
        args: &[&OsStr],
    ) -> raun::proc::TestChild {
        let display = rec.dir.path().join("wl");
        let mut all: Vec<(&str, &OsStr)> = vec![
            (stig::HOME_VAR, home.as_os_str()),
            ("WAYLAND_DISPLAY", display.as_os_str()),
        ];
        all.extend_from_slice(env);
        // a test never starts a hub (`ratatoskr ensure`) that would outlive it
        let mut given: Vec<&OsStr> = vec![OsStr::new("--no-ensure")];
        given.extend_from_slice(args);
        raun::proc::TestChild::start(Path::new(env!("CARGO_BIN_EXE_drgnx-editor")), &given, &all)
            .expect("spawn drgnx")
    }

    /// Close the editor's window and wait for it to end (its log is flushed then).
    fn close(b: &saman::Blocking, rec: &Recorder, mut ed: raun::proc::TestChild) {
        rec.control(b, r#"{"cmd":"close","surface":"focused"}"#);
        let st = ed.wait().unwrap();
        assert!(st.success(), "drgnx ended with {st}");
    }

    /// The FIELD of every event that has it in the log under `state`.
    fn logged(b: &saman::Blocking, state: &Path, field: &str) -> Vec<String> {
        let text = eitri::read_string(b, &state.join("log/drgnx.log"), 1 << 24).unwrap();
        text.lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| v["fields"][field].as_str().map(str::to_string))
            .collect()
    }

    /// A wait for a frame of an editor that ended says so, with the steps of its start: it does not wait for its bound. The
    /// bound is not measured: the words are other ones when it is over.
    #[test]
    fn a_wait_for_a_frame_of_an_editor_that_ended_says_why() {
        saman::entry(|b| {
            let rec = Recorder::start("mutter");
            let home = tempfile::tempdir().unwrap();
            let mut ed = editor(&rec, home.path(), &[], &[]);
            rec.on(&ed, home.path()).traced(b, "first-commit");
            rec.on(&ed, home.path()).frame(b, 1, "the first one");
            ed.kill();
            let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                rec.on(&ed, home.path())
                    .frame(b, 99, "that no editor draws");
            }));
            let said = *failed.unwrap_err().downcast::<String>().unwrap();
            assert!(
                said.starts_with("it never came: frame 99, that no editor draws; the editor ended"),
                "{said}"
            );
            for step in ["the display", "the registry's round trip", "the raster"] {
                assert!(
                    said.contains(&format!(r#""step":"{step}""#)),
                    "{step}: {said}"
                );
            }
        })
        .unwrap();
    }

    /// Every file under `dir`, relative to it.
    fn files(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for e in eitri::fs::read_dir(b, &d).unwrap().flatten() {
                let p = e.path();
                if eitri::fs::is_dir(b, &p) {
                    todo.push(p);
                } else {
                    out.push(p.strip_prefix(dir).unwrap().to_path_buf());
                }
            }
        }
        out
    }

    #[test]
    fn the_first_frame_is_presented_with_no_hub_and_no_file() {
        saman::entry(|b| {
            let rec = Recorder::start("mutter");
            let home = tempfile::tempdir().unwrap();
            let ed = editor(&rec, home.path(), &[], &[]);
            rec.on(&ed, home.path()).frame(b, 1, "the first one");
            rec.control(b, r#"{"cmd":"present","advance_ns":16666667}"#);
            // the shell posts the compositor's frame callback from its reader thread and a close from the host's, so a close
            // sent right after `present` can end the editor before it took the frame
            rec.on(&ed, home.path()).traced(b, "first-presented");
            close(b, &rec, ed);
            let state = home.path().join(".local/state/drgnx");
            // a step of the start stands in the log before it begins and after it ended
            let steps = logged(b, &state, "step");
            for step in ["the display", "the chrome", "the window", "the raster"] {
                assert_eq!(steps.iter().filter(|s| *s == step).count(), 2, "{steps:?}");
            }
            let points = logged(b, &state, "point");
            let at = |p: &str| points.iter().position(|x| x == p);
            let (start, commit, shown) = (
                at("process-start").expect("process-start"),
                at("first-commit").expect("first-commit"),
                at("first-presented").expect("first-presented"),
            );
            assert!(start < commit && commit < shown, "{points:?}");
        })
        .unwrap();
    }

    #[test]
    fn idle_window_wakes_zero_times() {
        saman::entry(|b| {
            let rec = Recorder::start("mutter");
            let home = tempfile::tempdir().unwrap();
            // the hub is there and the link is ready: a link that dials again waits on its backoff, a timed wakeup, and
            // only a ready one waits on nothing (hub-client.md, "Idle"). The stub is at the socket the editor looks for.
            let socket = runstav::paths::socket_path(
                b,
                &stig::Env::new(&[(stig::HOME_VAR, home.path().to_str().unwrap())], 0),
            );
            let pool = saman::Executor::new(1).unwrap();
            let stub = pool.block_on(erindi::stub::Stub::start_at(&socket, false));
            let ed = editor(&rec, home.path(), &[], &[]);
            rec.on(&ed, home.path()).frame(b, 1, "the first one");
            rec.control(b, r#"{"cmd":"present","advance_ns":16666667}"#);
            let pid = u32::try_from(ed.pid()).unwrap();
            // the link is ready when the stub has answered the editor's `hello`: the event, then the count
            pool.block_on(async {
                stund::real::timeout(HANG, stub.hello_answered(1))
                    .await
                    .expect("the editor never said hello to the hub")
            });
            // the first frame's callback and its log line settle first: one-second windows until one counts nothing (a
            // loaded machine settles later than a free one; the bound only ends an editor that never goes quiet)
            let mut quiet = false;
            for _ in 0..30 {
                let w = vag::wakeups(b, pid, Duration::from_secs(1)).unwrap();
                quiet = w.total == 0;
                if quiet {
                    break;
                }
            }
            assert!(quiet, "the editor never went quiet after its first frame");
            assert_eq!(stub.connections(), 1, "the link is ready before the count");
            // a fresh HOME has no `chrome` folder of overrides, so the editor watches HOME for the way to it. Another
            // program's entry in HOME, made inside the window, is not the editor's: the kernel tells the watch's own
            // thread (it reads the event, and cannot be spared that), and nothing of the editor wakes for it
            let entry = home.path().join("another-program.txt");
            // the thread ends 2 s into the window, long before the window does
            drop(
                saman::spawn_thread("test:home-entry", move |b| {
                    stund::sleep_blocking(Duration::from_secs(2));
                    eitri::replace_file(b, &entry, b"x").unwrap();
                })
                .unwrap(),
            );
            let w = vag::wakeups(b, pid, Duration::from_secs(10)).unwrap();
            let editor_wakes: Vec<_> = w
                .per_thread
                .iter()
                // the watch's own thread: `eitri::watch`'s owner (one per process), or notify's on macOS
                .filter(|(name, n)| {
                    !name.starts_with("eitri-watch") && !name.starts_with("notify-rs") && *n > 0
                })
                .collect();
            assert!(editor_wakes.is_empty(), "{:?}", w.per_thread);
            close(b, &rec, ed);
            drop(stub);
            drop(pool);
        })
        .unwrap();
    }

    #[test]
    fn a_minimised_window_does_no_work() {
        saman::entry(|b| {
            let rec = Recorder::start("mutter");
            let home = tempfile::tempdir().unwrap();
            let ed = editor(&rec, home.path(), &[], &[]);
            rec.on(&ed, home.path()).frame(b, 1, "the first one");
            rec.control(b, r#"{"cmd":"present","advance_ns":16666667}"#);
            rec.control(b, r#"{"cmd":"occlude"}"#);
            let hidden = serial(&rec.control(b,
            r#"{"cmd":"configure","surface":"focused","size":[800,600],"states":["suspended"]}"#,
        ));
            // shown again, it draws its new size: the configure that hid it never got a frame of its own
            let back = serial(&rec.control(
                b,
                r#"{"cmd":"configure","surface":"focused","size":[800,600],"states":[]}"#,
            ));
            rec.control(b, r#"{"cmd":"unocclude"}"#);
            rec.on(&ed, home.path())
                .frame(b, 2, "the one that shows the window again");
            close(b, &rec, ed);
            let acks: Vec<u64> = rec
                .toplevel_commits(b)
                .iter()
                .filter_map(|c| c["ack_serial"].as_u64())
                .collect();
            assert!(!acks.contains(&hidden), "a suspended window drew: {acks:?}");
            assert!(acks.contains(&back), "{acks:?}");
        })
        .unwrap();
    }

    #[test]
    fn a_frame_commits_every_layer_atomically() {
        saman::entry(|b2| {
            use glitnir::geom::Rect;
            use glitnir::layer::LayerKind;
            use kvardi::Px;
            use skel::api::{NHSHELL_ACK_CONTENT, ShellBackend, WindowDesc};
            use skel::event::ShellEvent;
            use skel::shell::{Native, Shell};
            use std::os::unix::ffi::OsStrExt;

            let rec = Recorder::start("mutter");
            // the compositor keeps the buffer it replaced last, so the third picture takes a third buffer
            rec.control(b2, r#"{"cmd":"mode","hold_buffers":1}"#);
            let display =
                std::ffi::CString::new(rec.dir.path().join("wl").as_os_str().as_bytes()).unwrap();
            let mut shell =
                Native::new(skel::wayland::WaylandShell::open(b2, Some(&display)).unwrap());
            let id = shell
                .window(&WindowDesc {
                    w: 200,
                    h: 100,
                    title: "t".into(),
                    app_id: "drgnx.test".into(),
                    flags: 0,
                })
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let serial = loop {
                match shell.next_event().map(|r| r.event) {
                    Some(ShellEvent::Configure(c)) => break c.serial,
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
            shell
                .window_mut(id)
                .unwrap()
                .layer(LayerKind::Root, None)
                .unwrap();
            // The xdg role's first commit (before the first configure) carries no buffer.
            let before = rec.toplevel_commits(b2).len();
            for n in 1..=3 {
                let win = shell.window_mut(id).unwrap();
                let leases = win.target(200, 100).unwrap().expect("a buffer is free");
                let all = Rect::new(Px(0), Px(0), Px(200), Px(100));
                assert!(win.show(leases, &[all]).unwrap());
                win.commit().unwrap();
                // the shell is this test's own: the recorder's own bound is enough
                rec.control(b2, &format!(r#"{{"cmd":"wait","for":"commits","n":{n}}}"#));
                assert_eq!(
                    rec.toplevel_commits(b2).len(),
                    before + n,
                    "one commit per Window::commit"
                );
            }
        })
        .unwrap();
    }

    /// With `render.gpu = always` the editor wakes the GPU (lavapipe in the check image); the driver's shader cache goes
    /// to the editor's own cache folder, so nothing else appears under `~/.cache`.
    #[test]
    fn a_gpu_run_writes_nothing_outside_its_own_cache() {
        saman::entry(|b| {
            let rec = Recorder::start("mutter");
            let home = tempfile::tempdir().unwrap();
            let config = home.path().join(".config/drgnx");
            eitri::fs::create_dir_all(b, &config).unwrap();
            eitri::fs::write(b, config.join("settings.toml"), "render.gpu = \"always\"\n").unwrap();
            let ed = editor(&rec, home.path(), &[], &[]);
            let drawn = |n: usize| rec.on(&ed, home.path()).frame(b, n, "of the GPU run");
            drawn(1);
            // two more frames: the device the first one asked for draws them once it is awake
            for (n, size) in [(2, "[800,600]"), (3, "[640,480]")] {
                rec.control(b, r#"{"cmd":"present","advance_ns":16666667}"#);
                rec.control(
                    b,
                    &format!(
                        r#"{{"cmd":"configure","surface":"focused","size":{size},"states":[]}}"#
                    ),
                );
                drawn(n);
            }
            close(b, &rec, ed);
            let cache = home.path().join(".cache");
            let outside: Vec<PathBuf> = eitri::fs::read_dir(b, &cache)
                .map(|d| d.flatten().map(|e| e.path()).collect::<Vec<PathBuf>>())
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.file_name() != Some(OsStr::new("drgnx")))
                .collect();
            assert!(
                outside.is_empty(),
                "the run wrote outside its cache folder: {outside:?}"
            );
        })
        .unwrap();
    }

    #[test]
    fn dev_profile_never_touches_the_install() {
        saman::entry(|b| {
            let rec = Recorder::start("mutter");
            let home = tempfile::tempdir().unwrap();
            let ed = editor(
                &rec,
                home.path(),
                &[],
                &["--profile".as_ref(), "dev".as_ref()],
            );
            rec.on(&ed, home.path()).frame(b, 1, "the first one");
            close(b, &rec, ed);
            let written = files(b, home.path());
            assert!(!written.is_empty());
            for f in &written {
                assert!(
                    f.components().any(|c| c.as_os_str() == "drgnx")
                        && f.iter().skip_while(|c| *c != "drgnx").nth(1) == Some(OsStr::new("dev")),
                    "{} is outside the dev profile's folders",
                    f.display()
                );
            }
        })
        .unwrap();
    }

    /// The window size the editor starts at (the approved look, 1440 x 900).
    const START: (i64, i64) = (1440, 900);

    /// The files that the root's listing has after the folder `src`. The row of the last one is the mark of a frame that
    /// has the rows: nothing else draws so far down in the Explorer.
    const FILES: [&str; 9] = [
        "a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt", "h.txt", "i.txt",
    ];

    fn listing() -> serde_json::Value {
        crate::explorer::tree(&["src"], &FILES)
    }

    /// The middle (logical px) of the block that says TEXT in a window at the start size, with a project open that has
    /// the folder `src`: the editor draws the same window, so this is where the pointer goes.
    fn place(b: &saman::Blocking, text: &str) -> (f32, f32) {
        let dir = tempfile::tempdir().unwrap();
        let rt = crate::explorer::pool();
        let (stub, mut app, _) = crate::explorer::opened(b, &rt, dir.path(), listing());
        let at = crate::common::middle(&mut app, 1, text);
        drop(app);
        drop(stub);
        at
    }

    /// The editor on a fresh recorder with a project that has the folder `src`, and a stub hub that holds its listings.
    struct Started {
        rec: Recorder,
        ed: raun::proc::TestChild,
        stub: erindi::stub::Stub,
        rt: saman::Executor,
        root: PathBuf,
        /// The project's folder, and the editor's HOME.
        dirs: (tempfile::TempDir, tempfile::TempDir),
    }

    impl Started {
        fn new(b: &saman::Blocking, profile: &str) -> Started {
            Started::told(b, profile, None)
        }

        /// [`Started::new`], with TELL sent to the recorder before the editor starts.
        fn told(b: &saman::Blocking, profile: &str, tell: Option<&str>) -> Started {
            let dir = tempfile::tempdir().unwrap();
            let home = tempfile::tempdir().unwrap();
            let root = dir.path().join("proj");
            eitri::fs::create_dir_all(b, root.join("src")).unwrap();
            let root = eitri::fs::canonicalize(b, &root).unwrap();
            let socket = runstav::paths::socket_path(
                b,
                &stig::Env::new(&[(stig::HOME_VAR, home.path().to_str().unwrap())], 0),
            );
            let rt = crate::explorer::pool();
            let stub = rt.drive(erindi::stub::Stub::start_at(&socket, false));
            stub.hold("explorer/list");
            let rec = Recorder::start_auto(profile);
            if let Some(tell) = tell {
                rec.control(b, tell);
            }
            let ed = editor(&rec, home.path(), &[], &[root.as_os_str()]);
            rec.on(&ed, home.path()).frame(b, 1, "the first one");
            Started {
                rec,
                ed,
                stub,
                rt,
                root,
                dirs: (dir, home),
            }
        }

        /// The next listing of the folder DIR that the editor asks for; 10 s only ends an editor that never asks.
        fn asked(&mut self, dir: &Path) -> serde_json::Value {
            let want = dir.to_string_lossy().into_owned();
            let stub = &mut self.stub;
            self.rt.drive(async {
                stund::real::timeout(Duration::from_secs(10), async {
                    loop {
                        let r = stub.next().await;
                        if r["method"] == "explorer/list" && r["params"]["dir"] == want.as_str() {
                            return r;
                        }
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("the editor never asked for the listing of {want}"))
            })
        }

        /// Answer the root's listing once it is asked for, and wait for a frame that has its rows. Other causes draw
        /// frames too, so the next frame is not that one.
        fn draws_the_listing(&mut self, b: &saman::Blocking) {
            let root = self.root.clone();
            let request = self.asked(&root);
            let last = place(b, FILES[FILES.len() - 1]);
            assert!(
                !self.rec.drawn_at(b, last),
                "a row is there before the listing"
            );
            self.stub
                .push(&serde_json::json!({"id": request["id"], "result": listing()}));
            loop {
                // counted before the look: a frame that comes in between ends the wait
                let n = self.rec.buffers(b);
                if self.rec.drawn_at(b, last) {
                    break;
                }
                self.watched().frame(b, n + 1, "with the rows of the root");
            }
        }

        fn watched(&self) -> Watched<'_> {
            self.rec.on(&self.ed, self.dirs.1.path())
        }

        /// The focus, as GNOME gives it after the first frame: keyboard focus, then a configure of the same size; the
        /// editor's commit that acks it.
        fn focus_configure(&self, b: &saman::Blocking) {
            self.rec
                .control(b, r#"{"cmd":"focus","surface":"toplevel"}"#);
            let sent = self.rec.control(
                b,
                r#"{"cmd":"configure","surface":"focused","states":["activated"]}"#,
            );
            self.watched().ack(b, serial(&sent));
        }

        fn close(self, b: &saman::Blocking) {
            close(b, &self.rec, self.ed);
            drop(self.stub);
            drop(self.rt);
        }
    }

    impl Recorder {
        /// How many toplevel commits with a buffer the log has.
        fn buffers(&self, b: &saman::Blocking) -> usize {
            self.toplevel_commits(b)
                .iter()
                .filter(|c| !c["buffer"].is_null())
                .count()
        }

        /// Whether the output's picture has something at AT (logical px, which are the output's pixels at its scale of
        /// 1): a short line through it has more than one colour.
        fn drawn_at(&self, b: &saman::Blocking, at: (f32, f32)) -> bool {
            let path = self.dir.path().join("snap.bgra");
            let reply = self.control(
                b,
                &format!(
                    r#"{{"cmd":"snapshot","path":"{}","format":"bgra"}}"#,
                    path.display()
                ),
            );
            let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
            let width = reply["w"].as_u64().expect("the width") as usize;
            let px = eitri::fs::read(b, &path).unwrap();
            let start = (at.1 as usize * width + at.0 as usize - 8) * 4;
            let line = px[start..start + 16 * 4].as_chunks::<4>().0;
            line.iter().any(|p| p != &line[0])
        }

        fn click(&self, b: &saman::Blocking, at: (f32, f32)) {
            self.control(
                b,
                &format!(r#"{{"cmd":"pointer","pos":[{},{}]}}"#, at.0, at.1),
            );
            for state in ["press", "release"] {
                self.control(
                    b,
                    &format!(r#"{{"cmd":"button","button":272,"state":"{state}"}}"#),
                );
            }
        }
    }

    fn first_size(b: &saman::Blocking, profile: &str) -> (i64, i64) {
        let t = Started::new(b, profile);
        let first = t
            .rec
            .toplevel_commits(b)
            .into_iter()
            .find(|c| !c["buffer"].is_null())
            .expect("a buffer");
        t.close(b);
        let n = |k: &str| first["buffer"][k].as_i64().expect("a size");
        (n("w"), n("h"))
    }

    /// Where the editor's descriptor FD points.
    fn open_as(b: &saman::Blocking, ed: &raun::proc::TestChild, fd: i32) -> PathBuf {
        eitri::fs::read_link(b, format!("/proc/{}/fd/{fd}", ed.pid())).unwrap()
    }

    /// Proves: an editor that `drgnx` let go of writes to `/dev/null` from its window's opening on, so neither it nor a
    /// program it starts is left with a closed pipe.
    #[test]
    fn a_detached_editor_writes_to_dev_null_once_its_window_is_open() {
        saman::entry(|b| {
            let rec = Recorder::start("mutter");
            let home = tempfile::tempdir().unwrap();
            let args: [&OsStr; 2] = ["--announce-window".as_ref(), "--detach-output".as_ref()];
            let mut ed = editor(&rec, home.path(), &[], &args);
            // the window's line comes with the first picture: a wait for that one says why there is none
            rec.on(&ed, home.path()).frame(b, 1, "the first one");
            assert_eq!(ed.read_line().unwrap(), "drgnx: window open\n");
            // the end of stdout is the redirect's own mark: stderr goes first
            assert_eq!(ed.read_line().unwrap(), "");
            for fd in [1, 2] {
                assert_eq!(
                    open_as(b, &ed, fd),
                    Path::new("/dev/null"),
                    "descriptor {fd}"
                );
            }
            close(b, &rec, ed);
        })
        .unwrap();
    }

    /// Proves: an editor that `drgnx --wait` waits for keeps its stderr.
    #[test]
    fn an_editor_that_is_waited_for_keeps_its_stderr() {
        saman::entry(|b| {
            let rec = Recorder::start_auto("mutter");
            let home = tempfile::tempdir().unwrap();
            let args: [&OsStr; 1] = ["--announce-window".as_ref()];
            let mut ed = editor(&rec, home.path(), &[], &args);
            rec.on(&ed, home.path()).frame(b, 1, "the first one");
            assert_eq!(ed.read_line().unwrap(), "drgnx: window open\n");
            // a later frame: the loop is past the place where it would redirect
            let sent = resize(b, &rec, (800, 600));
            rec.on(&ed, home.path()).ack(b, sent);
            assert_ne!(open_as(b, &ed, 2), Path::new("/dev/null"));
            close(b, &rec, ed);
        })
        .unwrap();
    }

    /// An editor on a manual clock whose compositor never answers the callback of its first frame.
    fn stuck_editor(b: &saman::Blocking) -> (Recorder, tempfile::TempDir, raun::proc::TestChild) {
        let rec = Recorder::start("mutter");
        let home = tempfile::tempdir().unwrap();
        let ed = editor(&rec, home.path(), &[], &[]);
        rec.on(&ed, home.path()).frame(b, 1, "the first one");
        rec.control(b, r#"{"cmd":"mode","forget_frames":true}"#);
        (rec, home, ed)
    }

    /// A configure of `size`; its serial.
    fn resize(b: &saman::Blocking, rec: &Recorder, size: (i32, i32)) -> u64 {
        let (w, h) = size;
        serial(&rec.control(
            b,
            &format!(r#"{{"cmd":"configure","surface":"focused","size":[{w},{h}],"states":[]}}"#),
        ))
    }

    /// Wait until N frame callbacks wait: the editor asked again for one that did not come.
    fn asked_again(b: &saman::Blocking, editor: &Watched<'_>, n: u64) {
        let wait = format!(r#""for":"frames","n":{n}"#);
        editor.until(b, &wait, &format!("{n} frame callbacks that wait"), || ());
    }

    /// The compositor shows a frame, and the editor draws what configure `serial` asks for.
    fn shows_and_draws(b: &saman::Blocking, rec: &Recorder, editor: &Watched<'_>, serial: u64) {
        rec.control(b, r#"{"cmd":"present","advance_ns":16666667}"#);
        editor.ack(b, serial);
    }

    #[test]
    fn a_window_draws_again_when_a_frame_callback_is_never_answered() {
        saman::entry(|b| {
            let (rec, home, ed) = stuck_editor(b);
            let editor = rec.on(&ed, home.path());
            let serial = resize(b, &rec, (800, 600));
            asked_again(b, &editor, 1);
            shows_and_draws(b, &rec, &editor, serial);
            close(b, &rec, ed);
        })
        .unwrap();
    }

    /// Proves: a `FRAME_READY` that says only that a commit is owed frees no window. Freed, it would draw a frame for
    /// the first size too, before the compositor showed anything.
    #[test]
    fn a_window_that_owes_only_a_commit_is_not_freed() {
        saman::entry(|b| {
            let (rec, home, ed) = stuck_editor(b);
            let editor = rec.on(&ed, home.path());
            resize(b, &rec, (800, 600));
            asked_again(b, &editor, 1);
            let serial = resize(b, &rec, (1000, 700));
            asked_again(b, &editor, 2);
            shows_and_draws(b, &rec, &editor, serial);
            assert_eq!(rec.buffers(b), 2, "the first frame and the last size's");
            close(b, &rec, ed);
        })
        .unwrap();
    }

    /// Proves: the answer to the first frame's own callback frees the window, also when the window has asked again
    /// meanwhile. A configure that comes together with that answer makes the order: the UI thread takes the configure and
    /// asks again before the reader thread takes the answer.
    #[test]
    fn a_window_draws_when_its_callback_is_answered_after_it_asked_again() {
        saman::entry(|b| {
            let rec = Recorder::start("mutter");
            let home = tempfile::tempdir().unwrap();
            let ed = editor(&rec, home.path(), &[], &[]);
            let editor = rec.on(&ed, home.path());
            editor.frame(b, 1, "the first one");
            let serial = resize(b, &rec, (800, 600));
            asked_again(b, &editor, 2);
            rec.control(
                b,
                r#"{"cmd":"present","advance_ns":16666667,"callbacks":1}"#,
            );
            editor.ack(b, serial);
            close(b, &rec, ed);
        })
        .unwrap();
    }

    #[test]
    fn the_window_starts_at_the_looks_size() {
        saman::entry(|b| assert_eq!(first_size(b, "mutter"), START)).unwrap();
    }

    #[test]
    fn the_window_starts_inside_the_compositors_bounds() {
        saman::entry(|b| assert_eq!(first_size(b, "mutter-bounds"), (1280, 760))).unwrap();
    }

    #[test]
    fn a_key_after_the_focus_configure_is_drawn() {
        saman::entry(|b| {
            let t = Started::new(b, "mutter");
            t.focus_configure(b);
            let n = t.rec.buffers(b);
            // Ctrl+P: quick open
            for (code, state) in [
                (29, "press"),
                (25, "press"),
                (25, "release"),
                (29, "release"),
            ] {
                t.rec.control(
                    b,
                    &format!(r#"{{"cmd":"key","keycode":{code},"state":"{state}"}}"#),
                );
            }
            t.watched().frame(b, n + 1, "after Ctrl+P");
            t.close(b);
        })
        .unwrap();
    }

    #[test]
    fn a_listing_that_arrives_after_the_focus_configure_is_drawn() {
        saman::entry(|b| {
            let mut t = Started::new(b, "mutter");
            t.focus_configure(b);
            t.draws_the_listing(b);
            t.close(b);
        })
        .unwrap();
    }

    #[test]
    fn a_click_presses_the_button_at_its_place() {
        saman::entry(|b| {
            let at = place(b, "Maximise");
            let t = Started::new(b, "mutter");
            // the keyboard focus alone: no configure comes with it
            t.rec.control(b, r#"{"cmd":"focus","surface":"toplevel"}"#);
            t.rec.click(b, at);
            t.rec.control(
                b,
                r#"{"cmd":"wait","for":"input","req":"xdg_toplevel.set_maximized","since":0,"timeout_ms":10000}"#,
            );
            t.close(b);
        })
        .unwrap();
    }

    #[test]
    fn a_click_opens_the_explorer_row_at_its_place() {
        saman::entry(|b| {
            let at = place(b, "src");
            let mut t = Started::new(b, "mutter");
            // a frame of another cause comes first: it has no rows, and a click on it opens nothing
            t.focus_configure(b);
            t.draws_the_listing(b);
            t.rec.control(b, r#"{"cmd":"focus","surface":"toplevel"}"#);
            t.rec.click(b, at);
            let src = t.root.join("src");
            t.asked(&src);
            t.close(b);
        })
        .unwrap();
    }

    impl Recorder {
        fn pointer(&self, b: &saman::Blocking, at: (f32, f32)) {
            self.control(
                b,
                &format!(r#"{{"cmd":"pointer","pos":[{},{}]}}"#, at.0, at.1),
            );
        }

        /// The first pointer shape that the editor asked for since the entry SEQ of the input log, and its own entry's
        /// number; 10 s only ends an editor that asks for none.
        fn shape_after(&self, b: &saman::Blocking, seq: u64) -> (String, u64) {
            let got = self.control(
                b,
                &format!(
                    r#"{{"cmd":"wait","for":"input","req":"set_shape","since":{},"timeout_ms":10000}}"#,
                    seq + 1
                ),
            );
            let got: serde_json::Value = serde_json::from_str(&got).unwrap();
            let entry = &got["entry"];
            (
                entry["shape"].as_str().expect("a shape").to_owned(),
                entry["seq"].as_u64().expect("a number"),
            )
        }
    }

    /// The middles of the file's text, of the divider beside the Explorer and of a button, in a window at the start size.
    fn places(b: &saman::Blocking) -> [(f32, f32); 3] {
        let dir = tempfile::tempdir().unwrap();
        let rt = crate::explorer::pool();
        let (stub, mut app, file) =
            crate::pane::started(b, &rt, dir.path(), ("a.txt", b"one\ntwo\n", false));
        crate::pane::read_done(b, &rt, &mut app, &file);
        let view = crate::thumb::views(&mut app)[0];
        let button = crate::common::middle(&mut app, 1, "Maximise");
        let cards = app.cards(1);
        drop((app, stub, rt));
        let y = view.y.0 + view.h.0 / 2.0;
        [
            (view.x.0 + view.w.0 / 2.0, y),
            ((cards[0].x.0 + cards[0].w.0 + cards[1].x.0) / 2.0, y),
            button,
        ]
    }

    /// Proves: the editor tells the desktop each new shape of the pointer once, and all of them again after a new enter.
    #[test]
    fn the_desktop_gets_each_new_shape_of_the_pointer_once() {
        saman::entry(|b| {
            let [text, divider, button] = places(b);
            let dir = tempfile::tempdir().unwrap();
            let home = tempfile::tempdir().unwrap();
            let file = dir.path().join("a.txt");
            eitri::fs::write(b, &file, b"one\ntwo\n").unwrap();
            let rec = Recorder::start_auto("mutter");
            let ed = editor(&rec, home.path(), &[], &[file.as_os_str()]);
            rec.on(&ed, home.path()).frame(b, 1, "the first one");
            rec.control(b, r#"{"cmd":"focus","surface":"toplevel"}"#);
            // the enter gives the default shape; the file's text can come later than the pointer, which stays still
            rec.pointer(b, text);
            let (mut shape, mut seq) = rec.shape_after(b, 0);
            while shape != "text" {
                assert_eq!(shape, "default");
                (shape, seq) = rec.shape_after(b, seq);
            }
            for i in 0..50 {
                rec.pointer(b, (text.0 + i as f32, text.1));
            }
            // the next shape is the divider's: the motions over the text sent none
            for (at, want) in [(divider, "ew-resize"), (button, "default")] {
                rec.pointer(b, at);
                (shape, seq) = rec.shape_after(b, seq);
                assert_eq!(shape, want);
            }
            // an enter again: a turn that still knows the place before can say its shape (the default) once more
            rec.pointer(b, (5000.0, 5000.0));
            rec.pointer(b, text);
            (shape, seq) = rec.shape_after(b, seq);
            while shape != "text" {
                assert_eq!(shape, "default", "after a new enter");
                (shape, seq) = rec.shape_after(b, seq);
            }
            close(b, &rec, ed);
        })
        .unwrap();
    }
    #[test]
    fn a_change_is_drawn_when_the_compositor_discards_each_feedback() {
        saman::entry(|b| {
            let discard = r#"{"cmd":"mode","feedback":"discarded"}"#;
            let mut t = Started::told(b, "mutter", Some(discard));
            t.draws_the_listing(b);
            t.close(b);
        })
        .unwrap();
    }

    #[test]
    fn a_change_is_drawn_with_no_presentation_protocol() {
        saman::entry(|b| {
            let mut t = Started::new(b, "no-presentation");
            t.draws_the_listing(b);
            t.close(b);
        })
        .unwrap();
    }

    /// Proves: a window that starts suspended gets no frame, and the editor says that it is open all the same.
    #[test]
    fn a_window_that_starts_suspended_is_announced() {
        saman::entry(|b| {
            let rec = Recorder::start_auto("mutter-suspended");
            let home = tempfile::tempdir().unwrap();
            let args: [&OsStr; 1] = ["--announce-window".as_ref()];
            let mut ed = editor(&rec, home.path(), &[], &args);
            let mut out = ed.take_stdout().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let reader = saman::spawn_thread("window-line", move |_b| {
                let mut line = String::new();
                out.read_line(&mut line).unwrap();
                tx.send(line).unwrap_or_default();
            })
            .unwrap();
            // 10 s only ends an editor that says nothing
            let line = saman::recv_timeout(b, &rx, Duration::from_secs(10));
            let drawn = rec.buffers(b);
            // its end of file ends a reader that still waits
            drop(ed);
            saman::join(b, reader).unwrap();
            let line = line.expect("the editor says nothing of its window");
            assert_eq!((line.as_str(), drawn), ("drgnx: window open\n", 0));
        })
        .unwrap();
    }
}
