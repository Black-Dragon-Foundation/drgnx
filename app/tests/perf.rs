//! The text pane's timing rows (K-perf). They are `#[ignore]`: they run on a quiet desktop in the manager's timing batch
//! (`docs/develop/testing.md`), never in a gate. A scroll row goes the whole way of a picture: the command, the frame, the
//! raster, which paints straight into the window's buffer, and the commit, on a `ritari` display (`NH_RECORDER`).
//! test-pattern: time one call with the real clock and hold it to the bar.

use std::ffi::CString;
use std::io::Write as _;
use std::os::fd::BorrowedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use drgnx::frame::{App, Changed};
use drgnx::raster::{Compose as _, Composed, Painted, Scenes};
use drgnx::run::{Presented, Targets as _, present};
use glitnir::layer::{Frame, LayerKind};
use glitnir::paint::Painters;
use glitnir::pool::Leases;
use glitnir::prim::Work;
use skel::api::{NHSHELL_READY_CONTENT, NHSHELL_READY_OWED, WindowDesc};
use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, Record, ShellEvent};
use skel::shell::{Native, Shell as _};
use skel::wayland::WaylandShell;

use crate::common;
use crate::explorer::{Wire, app_at, app_without_window, pool, woken};
use crate::first_frame::live_frame_path::Recorder;
use crate::moved::{Layers, keep, keys, pointer_at, views_of};

/// The last line of the huge file.
const END: &str = "the end";

/// A file of 2 GiB of text lines in DIR.
fn huge(b: &saman::Blocking, dir: &Path) -> PathBuf {
    let file = dir.join("huge.log");
    let chunk = format!("{}\n", "x".repeat(63)).repeat(16 * 1024);
    let mut out = eitri::fs::append(b, &file, true).unwrap();
    for _ in 0..2048 {
        out.write_all(chunk.as_bytes()).unwrap();
    }
    writeln!(out, "{END}").unwrap();
    file
}

/// The resident memory of this process, bytes.
fn resident(b: &saman::Blocking) -> u64 {
    let status = eitri::fs::read_sys_to_string(b, "/proc", "/proc/self/status").unwrap();
    let kib = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|l| l.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap();
    kib * 1024
}

/// An editor over the project DIR, drawn once, with a window of SIZE.
fn editor(b: &saman::Blocking, rt: &saman::Executor, dir: &Path, size: (i32, i32)) -> (Wire, App) {
    let stub = Wire::start(rt);
    stub.hold("explorer/list");
    let mut app = app_at(b, rt, dir, stub.socket());
    common::configure(&mut app, 1, size);
    common::draw(&mut app, b, 1);
    (stub, app)
}

/// Turn the app at each of its wakes until DONE says so.
async fn until(b: &saman::Blocking, app: &mut App, done: impl Fn(&mut App) -> bool) {
    while !done(app) {
        woken(app).await;
        let (changed, _) = app.poll_hub_told(b).unwrap();
        if changed != Changed::Nothing {
            common::draw(app, b, 1);
        }
    }
}

fn open(b: &saman::Blocking, app: &mut App, file: &Path) {
    app.open_now(b, file).unwrap();
    app.open_named_file(1).unwrap();
}

#[test]
#[ignore = "timing: a quiet desktop"]
fn open_2gb_first_paint_under_250ms() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let file = huge(b, dir.path());
        let (stub, mut app) = editor(b, &rt, dir.path(), (1440, 900));
        let t = stund::Instant::now();
        open(b, &mut app, &file);
        rt.drive(until(b, &mut app, |app| !app.window_rows(1).is_empty()));
        let took = t.elapsed();
        assert!(took < Duration::from_millis(250), "{took:?}");
        drop((stub, app));
    })
    .unwrap();
}

#[test]
#[ignore = "timing: a quiet desktop"]
fn rss_after_opening_2gb_under_100mb() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let file = huge(b, dir.path());
        let (stub, mut app) = editor(b, &rt, dir.path(), (1440, 900));
        let before = resident(b);
        open(b, &mut app, &file);
        rt.drive(until(b, &mut app, |app| !app.window_rows(1).is_empty()));
        // the end shows once the whole file is indexed
        rt.drive(until(b, &mut app, |app| {
            app.run_id(b, 1, "view.bottom", serde_json::Value::Null);
            common::draw(app, b, 1);
            app.window_rows(1).last().is_some_and(|r| r == END)
        }));
        let grew = resident(b).saturating_sub(before);
        assert!(grew < 100 * 1024 * 1024, "{grew} bytes");
        drop((stub, app));
    })
    .unwrap();
}

/// One vblank at 120 Hz: a picture that takes longer misses it.
const VBLANK: Duration = Duration::from_micros(8_333);

/// What one picture took, from the command to the commit.
#[derive(Clone, Copy)]
struct Took {
    /// The UI thread: the command, the buffer and the frame's layers.
    build: Duration,
    /// The raster: the paint into the buffer.
    raster: Duration,
    /// The UI thread again: the commit.
    show: Duration,
    /// The pages that the raster took new from the system. A count, not a time.
    faults: u64,
}

impl Took {
    fn whole(&self) -> Duration {
        self.build + self.raster + self.show
    }

    fn ui(&self) -> Duration {
        self.build + self.show
    }
}

/// The pages that this thread took new from the system so far.
fn faults(b: &saman::Blocking) -> u64 {
    let stat = eitri::fs::read_sys_to_string(b, "/proc", "/proc/thread-self/stat").unwrap();
    // the name (field 2) may hold blanks: the fields are counted from its end; the count is field 10
    let (_, rest) = stat.rsplit_once(')').unwrap();
    rest.split_whitespace().nth(7).unwrap().parse().unwrap()
}

/// A window on a recorder's display, driven as the run loop drives it, but with the raster on this thread: each part of
/// a picture is timed by itself, and nothing else runs meanwhile.
pub(crate) struct Screen {
    pub(crate) rec: Recorder,
    shell: Native,
    scenes: Scenes,
    /// The last scene of each layer.
    pub(crate) last: Layers,
    pub(crate) id: u64,
}

impl Screen {
    /// A window of SIZE (device px, scale 1) for APP, its first picture shown.
    fn open(b: &saman::Blocking, app: &mut App, (w, h): (i32, i32)) -> Screen {
        let rec = Recorder::start(w, h, 120);
        let display = CString::new(rec.display().as_os_str().as_bytes()).unwrap();
        let shell = WaylandShell::open_with(b, Some(&display), false).unwrap();
        let mut shell = Native::new(shell);
        let id = shell
            .window(&WindowDesc {
                w,
                h,
                title: "perf".into(),
                app_id: "drgnx".into(),
                flags: 0,
            })
            .unwrap();
        shell
            .window_mut(id)
            .unwrap()
            .layer(LayerKind::Root, None)
            .unwrap();
        app.add_window(id, (w, h), 120);
        let gap = mot::Theme::builtin()[0].colour(mot::Token::Gap).to_argb();
        let mut screen = Screen {
            rec,
            shell,
            scenes: Scenes::new(gap),
            last: Layers::new(),
            id,
        };
        // the first configure asks for the first picture
        while screen.picture(b, app, stund::Instant::now()).is_none() {
            screen.wait(&[]);
            screen.pump(app);
        }
        assert_eq!(app.size_px(id), Some((w, h)), "the window's size");
        screen
    }

    /// Wait for the shell, or for one of OTHERS.
    #[track_caller]
    fn wait(&self, others: &[BorrowedFd<'_>]) {
        // SAFETY: the shell keeps its wake descriptor open while it lives, which is past this wait.
        let mut fds = vec![unsafe { BorrowedFd::borrow_raw(self.shell.wake_fd()) }];
        fds.extend(others);
        common::live::readable(&fds, "an event of the shell");
    }

    /// The shell's events into APP, as the run loop passes them on.
    fn pump(&mut self, app: &mut App) {
        while let Some(rec) = self.shell.next_event() {
            if matches!(rec.event, ShellEvent::FrameReady) {
                let bits = self.shell.backend().window_ready(rec.window).unwrap();
                if bits & NHSHELL_READY_OWED != 0 {
                    self.shell.backend().present_bare(rec.window).unwrap();
                }
                if bits & NHSHELL_READY_CONTENT == 0 {
                    continue;
                }
            }
            assert_ne!(app.step(rec).unwrap(), Changed::Quit);
        }
    }

    /// APP's next picture, when it has one: the buffers first, and then its frame, as the run loop does.
    pub(crate) fn begin(&mut self, b: &saman::Blocking, app: &mut App) -> Option<(Frame, Leases)> {
        let id = app.due().first().copied()?;
        let size = app.size_px(id).unwrap();
        let leases = self
            .shell
            .target(id, size)
            .expect("a target")
            .expect("a buffer is free");
        match app.draw(b, id).expect("a frame") {
            Some(frame) => Some((frame, leases)),
            None => {
                self.shell.give_back(id, leases);
                None
            }
        }
    }

    pub(crate) fn paint(
        &mut self,
        b: &saman::Blocking,
        frame: &Frame,
        leases: &mut Leases,
    ) -> Painted {
        self.scenes
            .compose(b, frame, leases)
            .expect("the picture is painted")
    }

    pub(crate) fn show(
        &mut self,
        app: &mut App,
        frame: &Frame,
        leases: Leases,
        painted: Painted,
    ) -> Presented {
        let pic = Composed {
            window: frame.window,
            scale_gen: frame.scale_gen,
            leases,
            painted: Some(painted),
        };
        present(&mut self.shell, app, pic)
            .unwrap()
            .expect("the picture is shown")
    }

    /// The compositor shows what SHOWN committed, and says so.
    pub(crate) fn vblank(&mut self, b: &saman::Blocking, app: &mut App, shown: Presented) {
        if !shown.asked {
            return;
        }
        // the commit is there once its frame callback waits: only then does the vblank answer it
        self.rec
            .control(b, r#"{"cmd":"wait","for":"frames","n":1}"#);
        self.rec
            .control(b, r#"{"cmd":"present","advance_ns":8333333}"#);
        while app.frame_in_flight(self.id) {
            self.wait(&[]);
            self.pump(app);
        }
    }

    /// The user pulls the window to SIZE, and APP hears it.
    pub(crate) fn pull(&mut self, b: &saman::Blocking, app: &mut App, size: (i32, i32)) {
        self.rec.control(
            b,
            &format!(
                r#"{{"cmd":"configure","surface":"focused","size":[{},{}],"states":["resizing"]}}"#,
                size.0, size.1
            ),
        );
        while app.size_px(self.id) != Some(size) {
            self.wait(&[]);
            self.pump(app);
        }
    }

    /// APP's next picture, when it has one: painted and committed, then shown by the compositor. The time of the UI thread's
    /// part counts from START; the wait for the compositor is in none of the times.
    fn picture(
        &mut self,
        b: &saman::Blocking,
        app: &mut App,
        start: stund::Instant,
    ) -> Option<(Took, Work)> {
        let (frame, mut leases) = self.begin(b, app)?;
        let build = start.elapsed();
        keep(&mut self.last, &frame);
        let before = faults(b);
        let t = stund::Instant::now();
        let painted = self.paint(b, &frame, &mut leases);
        let raster = t.elapsed();
        let faults = faults(b) - before;
        let work = painted.work;
        let t = stund::Instant::now();
        let shown = self.show(app, &frame, leases, painted);
        let show = t.elapsed();
        self.vblank(b, app, shown);
        let took = Took {
            build,
            raster,
            show,
            faults,
        };
        Some((took, work))
    }

    /// The next picture, for a test that asks for no time.
    pub(crate) fn next(&mut self, b: &saman::Blocking, app: &mut App) -> Option<Work> {
        self.picture(b, app, stund::Instant::now())
            .map(|(_, work)| work)
    }

    pub(crate) fn close(mut self) {
        self.shell.backend().close();
    }
}

/// The middle and the 99th percentile of what OF says of each of TIMES.
fn middle_and_p99(times: &[Took], of: impl Fn(&Took) -> Duration) -> (Duration, Duration) {
    let mut all: Vec<Duration> = times.iter().map(of).collect();
    all.sort();
    (all[all.len() / 2], all[all.len() * 99 / 100])
}

/// An editor over the project DIR that shows a long source file in a window of SIZE.
pub(crate) fn long_file(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    size: (i32, i32),
) -> (Wire, App, Screen) {
    let file = dir.join("long.rs");
    let text: String = (0..100_000)
        .map(|i| format!("    let value_{i} = call(\"text\", {i}); // a comment\n"))
        .collect();
    eitri::fs::write(b, &file, &text).unwrap();
    let stub = Wire::start(rt);
    stub.hold("explorer/list");
    let mut app = app_without_window(b, rt, dir, stub.socket());
    let mut screen = Screen::open(b, &mut app, size);
    let id = screen.id;
    app.open_now(b, &file).unwrap();
    app.open_named_file(id).unwrap();
    loop {
        while screen.picture(b, &mut app, stund::Instant::now()).is_some() {}
        if !app.window_rows(id).is_empty() {
            break;
        }
        screen.wait(&[app.inbox_fd()]);
        screen.pump(&mut app);
        app.poll_hub(b).unwrap();
    }
    (stub, app, screen)
}

/// What moves the text of the pane.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// The view goes on by one line.
    Line,
    /// The pointer pulls the thumb of the scroll bar to another place of the file.
    Bar,
}

/// The pointer on the scroll bar of the first pane of APP's window ID, at the share Y of its height.
fn on_the_bar(app: &mut App, id: u64, y: f32, state: u32) -> PointerEv {
    let pane = views_of(app, id)[0];
    let at = (pane.x.0 + pane.w.0 - 6.0, pane.y.0 + y * pane.h.0);
    pointer_at(at, 1.0, state)
}

fn step(b: &saman::Blocking, app: &mut App, id: u64, ev: ShellEvent) {
    app.step(Record::new(ev, id, 0)).unwrap();
    common::turn_only(app, b);
}

/// The pointer has the thumb of the scroll bar; the file is at its start.
fn take_the_thumb(b: &saman::Blocking, app: &mut App, id: u64) {
    let over = on_the_bar(app, id, 0.002, 0);
    step(b, app, id, ShellEvent::PointerMotion(over));
    let press = on_the_bar(app, id, 0.002, NHSHELL_BUTTON_PRESSED);
    step(b, app, id, ShellEvent::Button(press));
}

fn pull_the_thumb(b: &saman::Blocking, app: &mut App, id: u64, y: f32) {
    let pull = on_the_bar(app, id, y, NHSHELL_BUTTON_PRESSED);
    step(b, app, id, ShellEvent::PointerMotion(pull));
}

/// What N pictures of a long source file in a 4K window took, each after one STEP and painted by PAINTERS; the numbers are
/// said on stdout, with the work of the last picture.
fn frames(b: &saman::Blocking, what: Step, n: usize, painters: Painters) -> Vec<Took> {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, mut screen) = long_file(b, &rt, dir.path(), (3840, 2160));
    screen.scenes.set_painters(painters);
    let id = screen.id;
    if let Step::Bar = what {
        take_the_thumb(b, &mut app, id);
        while screen.next(b, &mut app).is_some() {}
    }
    let mut work = Work::default();
    let times: Vec<Took> = (0..n)
        .map(|i| {
            let start = stund::Instant::now();
            match what {
                Step::Line => {
                    app.run_id(b, id, "view.scroll-down", serde_json::Value::Null);
                }
                Step::Bar => {
                    pull_the_thumb(b, &mut app, id, 0.1 + (i * 37 % 80) as f32 / 100.0);
                }
            }
            let (took, cost) = screen
                .picture(b, &mut app, start)
                .expect("a step draws a picture");
            work = cost;
            took
        })
        .collect();
    let name = format!("{what:?} at 4K, {} threads", work.threads);
    let missed = times.iter().filter(|t| t.whole() > VBLANK).count();
    for (part, (middle, p99)) in [
        ("picture", middle_and_p99(&times, Took::whole)),
        ("build", middle_and_p99(&times, |t| t.build)),
        ("raster", middle_and_p99(&times, |t| t.raster)),
        ("show", middle_and_p99(&times, |t| t.show)),
    ] {
        annall::cli_out(&format!("{name}: {part}: middle {middle:?}, p99 {p99:?}")).unwrap();
    }
    annall::cli_out(&format!(
        "{name}: {missed} of {} pictures miss a vblank at 120 Hz; the last one: {work:?}",
        times.len()
    ))
    .unwrap();
    annall::cli_out(&format!(
        "{name}: new pages for each raster: middle {}",
        middle_faults(&times)
    ))
    .unwrap();
    screen.close();
    drop((stub, app));
    times
}

fn middle_faults(times: &[Took]) -> u64 {
    let mut all: Vec<u64> = times.iter().map(|t| t.faults).collect();
    all.sort_unstable();
    all[all.len() / 2]
}

/// The memory of a picture is there already when the next one is made, also in the second window that a process opens and
/// on another thread. A picture at 4K is 8,100 pages: to take them new for each picture costs more than to paint it.
/// One thread paints: the pages are counted by thread.
#[test]
fn a_picture_takes_no_new_memory() {
    let twice =
        |b: &saman::Blocking| [(); 2].map(|()| frames(b, Step::Line, 9, Painters::up_to(1)));
    saman::entry(|b| {
        let mut runs = Vec::from(twice(b));
        let other = saman::spawn_thread("test:raster", move |b| twice(b)).unwrap();
        runs.extend(saman::join(b, other).unwrap());
        let pages: Vec<u64> = runs.iter().map(|r| middle_faults(r)).collect();
        assert!(
            pages.iter().all(|p| *p < 1000),
            "new pages for each picture, by window: {pages:?}"
        );
    })
    .unwrap();
}

/// The sizes of a window, and what a screen with so many pixels is called.
const SIZES: [(&str, (i32, i32)); 3] = [
    ("1080p", (1920, 1080)),
    ("1440p", (2560, 1440)),
    ("4K", (3840, 2160)),
];

/// The work of a scroll of one line, a jump of the scroll bar and a step of the cursor in a window of SIZE, each after others
/// of its kind, so that every buffer of the window is in use. At most THREADS threads paint.
fn costs(b: &saman::Blocking, size: (i32, i32), threads: usize) -> [Work; 3] {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, mut screen) = long_file(b, &rt, dir.path(), size);
    screen.scenes.set_painters(Painters::up_to(threads));
    let id = screen.id;
    let [mut line, mut jump, mut cursor] = [Work::default(); 3];
    for _ in 0..4 {
        app.run_id(b, id, "view.scroll-down", serde_json::Value::Null);
        line = screen.next(b, &mut app).expect("a scroll draws a picture");
    }
    take_the_thumb(b, &mut app, id);
    for i in 1..5 {
        pull_the_thumb(b, &mut app, id, 0.1 * i as f32);
        jump = screen.next(b, &mut app).expect("a jump draws a picture");
    }
    let release = on_the_bar(&mut app, id, 0.4, 0);
    step(b, &mut app, id, ShellEvent::Button(release));
    for _ in 0..6 {
        keys(&mut app, b, id, "down");
        cursor = screen.next(b, &mut app).expect("a step draws a picture");
    }
    screen.close();
    drop((stub, app, rt));
    [line, jump, cursor]
}

/// WORKS as [`costs`] gives them, in words, for a window CALLED so.
fn in_words(called: &str, works: &[Work; 3]) -> String {
    let steps = [
        "a scroll of one line",
        "a jump of the scroll bar",
        "a step of the cursor",
    ];
    let lines = steps.iter().zip(works);
    lines
        .map(|(what, work)| format!("{called}: {what}: {work:?}\n"))
        .collect()
}

/// What a picture costs at 4K, in counts, with one thread and with several. No picture is copied on its way to the screen:
/// the bytes that are copied are only what the buffer of the picture had missed. The masks of the text are found when it is
/// laid out, and not again. More threads have the same work, but for the items that a cut goes through; a step of the cursor
/// stays on one thread.
#[test]
fn what_a_picture_costs_at_4k() {
    saman::entry(|b| {
        let all = [1, 4, 8].map(|threads| (threads, costs(b, (3840, 2160), threads)));
        let said: String = all
            .iter()
            .map(|(threads, works)| in_words(&format!("4K, {threads} threads"), works))
            .collect();
        annall::cli_out(&said).unwrap();
        let picture = 3840 * 2160 * 4;
        for (threads, works) in &all {
            for (work, alone) in works.iter().zip(&all[0].1) {
                assert!(
                    work.copied_bytes < picture / 20,
                    "a picture was copied:\n{said}"
                );
                assert_eq!((work.missing, work.looked_up), (0, 0), "{said}");
                assert_eq!(
                    (work.composed_px, work.items, work.glyphs, work.laid_px),
                    (alone.composed_px, alone.items, alone.glyphs, alone.laid_px),
                    "{said}"
                );
                assert!(work.threads <= *threads as u64, "{said}");
                let bands = work.threads * 4..=work.threads * 8;
                assert!(
                    (work.threads, work.bands) == (1, 1) || bands.contains(&work.bands),
                    "{said}"
                );
            }
            let [line, jump, cursor] = works;
            assert_eq!(cursor.bands, 1, "{said}");
            // the whole pane is copied, and the text of the whole pane is painted
            assert_eq!(line.threads > 1, *threads > 1, "{said}");
            assert!(jump.threads >= (*threads).min(4) as u64, "{said}");
        }
    })
    .unwrap();
}

/// A page in a small window has one painter: no other thread wakes. A larger one has as many as its work is worth, and only a
/// page at 4K has all four.
#[test]
fn a_small_page_has_one_painter() {
    saman::entry(|b| {
        let all = SIZES.map(|(called, size)| (called, costs(b, size, 4)));
        let said: String = all
            .iter()
            .map(|(called, works)| in_words(called, works))
            .collect();
        annall::cli_out(&said).unwrap();
        let painters = all.map(|(_, [_, jump, _])| jump.threads);
        assert_eq!(painters, [1, 2, 4], "{said}");
        let [(_, small), ..] = all;
        assert_eq!(small.map(|w| w.bands), [1, 1, 1], "{said}");
    })
    .unwrap();
}

#[test]
#[ignore = "timing: a quiet desktop"]
fn scroll_p99_under_8_3ms_at_4k() {
    saman::entry(|b| {
        let times = frames(b, Step::Line, 500, Painters::up_to(4));
        let (_, p99) = middle_and_p99(&times, Took::whole);
        assert!(p99 < Duration::from_micros(8_300), "{p99:?}");
    })
    .unwrap();
}

#[test]
#[ignore = "timing: a quiet desktop"]
fn ui_thread_work_per_scroll_frame_under_2ms() {
    saman::entry(|b| {
        let times = frames(b, Step::Line, 500, Painters::up_to(4));
        let (middle, _) = middle_and_p99(&times, Took::ui);
        assert!(middle < Duration::from_millis(2), "{middle:?}");
    })
    .unwrap();
}

/// One key that types at a thousand cursors in a file of 100,000 lines: from the key to the commit of its picture.
#[test]
#[ignore = "timing: a quiet desktop"]
fn a_key_at_a_thousand_cursors_p99_under_8_3ms_at_4k() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, mut screen) = long_file(b, &rt, dir.path(), (3840, 2160));
        let id = screen.id;
        for _ in 1..1000 {
            keys(&mut app, b, id, "ctrl+alt+down");
        }
        while screen.next(b, &mut app).is_some() {}
        assert!(app.window_text(id).contains("1,000 cursors"));
        let times: Vec<Took> = (0..300)
            .map(|_| {
                let start = stund::Instant::now();
                keys(&mut app, b, id, "x");
                let (took, _) = screen.picture(b, &mut app, start).expect("a picture");
                took
            })
            .collect();
        let (middle, p99) = middle_and_p99(&times, Took::whole);
        let (ui, _) = middle_and_p99(&times, Took::ui);
        annall::cli_out(&format!(
            "a key at 1,000 cursors: middle {middle:?}, p99 {p99:?}, the UI thread {ui:?}"
        ))
        .unwrap();
        assert!(p99 < Duration::from_micros(8_300), "{p99:?}");
        screen.close();
        drop((stub, app, rt));
    })
    .unwrap();
}
/// The raster's time by the count of threads, for a scroll of one line and for a jump of the scroll bar: the numbers are
/// said. Each picture has that many threads, also when its work is worth fewer. More threads are never slower than one.
#[test]
#[ignore = "timing: a quiet desktop"]
fn more_threads_paint_a_picture_sooner_at_4k() {
    saman::entry(|b| {
        for what in [Step::Line, Step::Bar] {
            let middle = |threads| {
                let times = frames(b, what, 300, Painters::exactly(threads));
                middle_and_p99(&times, |t| t.raster).0
            };
            let [one, two, four, eight] = [1, 2, 4, 8].map(middle);
            let said = format!("{what:?}: 1: {one:?}, 2: {two:?}, 4: {four:?}, 8: {eight:?}");
            assert!(two < one && four < one && eight < one, "{said}");
        }
    })
    .unwrap();
}
