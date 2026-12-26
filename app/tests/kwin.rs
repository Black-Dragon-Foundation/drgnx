//! The real path: the built `drgnx` under KWin's virtual backend (the GUI image), not under `ritari`.
//! test-pattern: start KWin, start the editor on its socket, read the editor's trace points, change the output's scale.
//!
//! `#[ignore]`: it needs `kwin_wayland`, `dbus-run-session` and `kscreen-doctor` (the GUI image
//! `localhost/drgnx-gui`) and `/dev/udmabuf` for KWin's software device (`kb/memory/kwin-needs-render-node.md`). Run it
//! there with `cargo nextest run -p drgnx --test it -E 'test(/^kwin::/)' --run-ignored only`.

use raun::proc::TestChild;
use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;
use stund::Instant;

/// The trace points the editor logged under HOME, in order.
fn points(b: &saman::Blocking, home: &Path) -> Vec<String> {
    let log = home.join(".local/state/drgnx/log/drgnx.log");
    let Ok(text) = eitri::read_string(b, &log, 1 << 24) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| v["fields"]["point"].as_str().map(str::to_string))
        .collect()
}

fn count(b: &saman::Blocking, home: &Path, point: &str) -> usize {
    points(b, home).iter().filter(|p| *p == point).count()
}

/// Wait (20 s at most) until COND holds.
fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        stund::sleep_blocking(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "needs KWin's virtual backend: the GUI image"]
fn the_real_window_opens_on_kwin_and_idles() {
    saman::entry(|b| {
        let run = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let socket = "wl-drgnx-test";
        let env: [(&str, &OsStr); 3] = [
            (stig::SYSTEM_RUNTIME_VAR, run.path().as_os_str()),
            ("WAYLAND_DISPLAY", OsStr::new(socket)),
            (stig::HOME_VAR, home.path().as_os_str()),
        ];
        let words = [
            "--",
            "kwin_wayland",
            "--virtual",
            "--no-lockscreen",
            "--no-global-shortcuts",
            "--socket",
            socket,
            "--width",
            "1280",
            "--height",
            "800",
            "--scale",
            "1",
        ];
        let args: Vec<&OsStr> = words.iter().map(OsStr::new).collect();
        let _kwin =
            TestChild::start(Path::new("dbus-run-session"), &args, &env).expect("start KWin");
        wait_for("KWin's socket", || {
            eitri::fs::present(b, run.path().join(socket))
        });

        let editor = TestChild::start(Path::new(env!("CARGO_BIN_EXE_drgnx-editor")), &[], &env)
            .expect("spawn drgnx");
        wait_for("the first frame to be presented", || {
            count(b, home.path(), "first-presented") == 1
        });
        // the first scale is one layout; then the thread waits
        wait_for("idle", || count(b, home.path(), "idle") >= 1);
        let before = count(b, home.path(), "scaled");

        // the output goes to 1.5: the compositor tells the window, which lays out once
        let status = TestChild::start(
            Path::new("kscreen-doctor"),
            &[OsStr::new("output.Virtual-0.scale.1.5")],
            &env,
        )
        .expect("kscreen-doctor")
        .wait()
        .unwrap();
        assert!(status.success(), "kscreen-doctor ended with {status}");
        wait_for("the scale change", || {
            count(b, home.path(), "scaled") > before
        });
        stund::sleep_blocking(Duration::from_secs(2));
        assert_eq!(
            count(b, home.path(), "scaled"),
            before + 1,
            "one layout for one change: {:?}",
            points(b, home.path())
        );

        // idle again: our threads never wake
        let pid = u32::try_from(editor.pid()).unwrap();
        vag::wakeups(b, pid, Duration::from_secs(1)).unwrap();
        let w = vag::wakeups(b, pid, Duration::from_secs(10)).unwrap();
        assert_eq!(w.total, 0, "{:?}", w.per_thread);
    })
    .unwrap();
}
