//! The text pane's timing rows (K-perf). They are `#[ignore]`: they run on a quiet desktop in the manager's timing batch
//! (`docs/develop/testing.md`), never in a gate.
//! test-pattern: time one call with the real clock and hold it to the bar.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use drgnx::frame::{App, Changed};

use crate::common;
use crate::explorer::{Wire, app_at, pool, woken};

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
    let status = eitri::fs::read_sys_to_string(b, "/proc/self", "status").unwrap();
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
    app.open_path(b, file).unwrap();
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

/// The times of 500 frames that each scroll a long source file by one line in a 4K window, sorted.
fn scroll_frames(b: &saman::Blocking) -> Vec<Duration> {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("long.rs");
    let text: String = (0..100_000)
        .map(|i| format!("    let value_{i} = call(\"text\", {i}); // a comment\n"))
        .collect();
    eitri::fs::write(b, &file, &text).unwrap();
    let (stub, mut app) = editor(b, &rt, dir.path(), (3840, 2160));
    open(b, &mut app, &file);
    rt.drive(until(b, &mut app, |app| !app.window_rows(1).is_empty()));
    let mut times: Vec<Duration> = (0..500)
        .map(|_| {
            let t = stund::Instant::now();
            app.run_id(b, 1, "view.scroll-down", serde_json::Value::Null);
            common::draw(&mut app, b, 1);
            t.elapsed()
        })
        .collect();
    times.sort();
    drop((stub, app));
    times
}

#[test]
#[ignore = "timing: a quiet desktop"]
fn scroll_p99_under_8_3ms_at_4k() {
    saman::entry(|b| {
        let times = scroll_frames(b);
        let p99 = times[times.len() * 99 / 100];
        assert!(p99 < Duration::from_micros(8_300), "{p99:?}");
    })
    .unwrap();
}

#[test]
#[ignore = "timing: a quiet desktop"]
fn ui_thread_work_per_scroll_frame_under_2ms() {
    saman::entry(|b| {
        let times = scroll_frames(b);
        let median = times[times.len() / 2];
        assert!(median < Duration::from_millis(2), "{median:?}");
    })
    .unwrap();
}
