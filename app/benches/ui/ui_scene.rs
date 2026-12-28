//! The window bench driver (docs/develop/ui.md, "The window bench"): the real `drgnx-editor` against `ritari` (the test
//! compositor, on a manual clock of 120 Hz) and a real `drgnx` hub, both in a temporary root, with a fixture project.
//! `cargo bench -p drgnx --bench ui_scene -- [SCENE...]` runs the scenes of `scenes/` named (all of them when none is).
//! The binaries come from the build beside this one (`cargo build -p drgnx -p ritari -p ratatoskr` first); `NH_RECORDER_BIN`
//! and `RATATOSKR_BIN` name others. Each scene prints one JSON line of what it measured.
//!
//! A frame is one `present` of 1/120 s on the compositor's manual clock, so a step "every frame" is one vblank, counted
//! and never slept for. The measures: `wakeups` (`vag::wakeups` of the editor over real seconds), and per scene the frames,
//! the commits, the commits that damaged, and the frames with no commit. A bar is a scene's `expect`; the scroll scene has
//! none until a first measurement sets the baseline (`crates/std/vag/baselines/ui.json`).

mod scene;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use raun::proc::TestChild;
use scene::{Expect, Measure, Step, parse};
use serde_json::{Value, json};
use stund::Instant;

/// One frame of the output at 120 Hz.
const FRAME_NS: u64 = 8_333_333;
/// The most a wait for the editor to settle may take (it only decides a failure, never a pass).
const SETTLE_FAILED_AFTER: Duration = Duration::from_secs(90);

/// Where the binaries are: beside the bench's own editor, or the variable.
fn bin(var: &str, name: &str) -> PathBuf {
    stig::var_os(var).map_or_else(
        || Path::new(env!("CARGO_BIN_EXE_drgnx-editor")).with_file_name(name),
        PathBuf::from,
    )
}

/// The fixture project's shape.
#[derive(Clone, Copy)]
enum Shape {
    /// 100 folders of 1,000 files: a project as it is.
    Nested,
    /// One folder of 100,000 files: the worst case of one listing.
    Flat,
    /// One source file of 100,000 lines, open in the text pane.
    Text,
}

/// The file of [`Shape::Text`], in the project's root.
const TEXT_FILE: &str = "long.rs";

/// The fixture project in DIR: files of no content, named so that the listing sorts the same each time, or the one file
/// of text.
fn fixture(b: &saman::Blocking, dir: &Path, shape: Shape) -> std::io::Result<()> {
    let (folders, files) = match shape {
        Shape::Nested => (100, 1_000),
        Shape::Flat => (1, 100_000),
        Shape::Text => {
            let text: String = (0..100_000)
                .map(|i| format!("    let value_{i} = call(\"text\", {i}); // a comment\n"))
                .collect();
            eitri::fs::write(b, dir.join(TEXT_FILE), text)?;
            return Ok(());
        }
    };
    for d in 0..folders {
        let folder = dir.join(format!("d{d:03}"));
        eitri::fs::create_dir_all(b, &folder)?;
        for f in 0..files {
            // a file of no content: opened for appending and made (no temporary file, no sync: 100,000 of them)
            eitri::fs::append(b, folder.join(format!("f{f:06}.rs")), true)?;
        }
    }
    Ok(())
}

/// One command to the compositor's control socket, and its reply.
fn send(b: &saman::Blocking, control: &Path, req: &Value) -> villa::Result<Value> {
    let mut s = eitri::socket::connect_unix(b, control).map_err(|e| {
        villa::Error::io("The compositor's control socket is not there.").with_source(e)
    })?;
    writeln!(s, "{req}")
        .map_err(|e| villa::Error::io("A command did not reach the compositor.").with_source(e))?;
    let mut line = String::new();
    BufReader::new(s)
        .read_line(&mut line)
        .map_err(|e| villa::Error::io("The compositor did not answer.").with_source(e))?;
    serde_json::from_str(&line)
        .map_err(|e| villa::Error::invalid("The compositor's answer is not JSON.").with_source(e))
}

/// What a scene measured.
#[derive(Default)]
struct Stats {
    frames: u64,
    commits: u64,
    damaged: u64,
    frames_without_commit: u64,
}

struct Run<'a> {
    b: &'a saman::Blocking,
    control: PathBuf,
    editor_pid: u32,
    /// The newest commit `seq` read from the compositor's log.
    seq: u64,
    stats: Stats,
    measures: BTreeMap<String, f64>,
    failures: Vec<String>,
}

impl Run<'_> {
    /// One vblank: the compositor presents, and the commits the editor made since are read.
    fn frame(&mut self) -> villa::Result<u64> {
        send(
            self.b,
            &self.control,
            &json!({"cmd": "present", "advance_ns": FRAME_NS}),
        )?;
        let log = send(
            self.b,
            &self.control,
            &json!({"cmd": "log", "since": self.seq + 1}),
        )?;
        let commits = log["commits"].as_array().cloned().unwrap_or_default();
        self.stats.frames += 1;
        for c in &commits {
            self.seq = self.seq.max(c["seq"].as_u64().unwrap_or(0));
            self.stats.commits += 1;
            if c["damage"].as_array().is_some_and(|d| !d.is_empty()) {
                self.stats.damaged += 1;
            }
        }
        if commits.is_empty() {
            self.stats.frames_without_commit += 1;
        }
        Ok(commits.len() as u64)
    }

    fn exec(&mut self, steps: &[Step]) -> villa::Result<()> {
        for s in steps {
            match s {
                Step::Command(c) => {
                    let r = send(self.b, &self.control, c)?;
                    if r["ok"] == Value::Bool(false) {
                        self.failures.push(format!("the command {c} failed: {r}"));
                    }
                }
                Step::WaitFrames(n) => {
                    for _ in 0..*n {
                        self.frame()?;
                    }
                }
                Step::Repeat {
                    count,
                    every,
                    steps,
                } => {
                    for _ in 0..*count {
                        self.exec(steps)?;
                        for _ in 0..*every {
                            self.frame()?;
                        }
                    }
                }
                Step::Measure {
                    what: Measure::Wakeups,
                    secs,
                } => {
                    let w = vag::wakeups(self.b, self.editor_pid, Duration::from_secs(*secs))
                        .map_err(|e| {
                            villa::Error::io("The editor's wakeups were not read.").with_source(e)
                        })?;
                    self.measures.insert("wakeups".into(), w.total as f64);
                    if w.total > 0 {
                        self.failures.push(format!(
                            "{} wakeups of the threads: {:?}",
                            w.total, w.per_thread
                        ));
                    }
                }
                Step::Expect(Expect::AtMost { what, max }) => match self.measures.get(what) {
                    Some(v) if v <= max => {}
                    Some(v) => self.failures.push(format!("{what} is {v}, over {max}")),
                    None => self.failures.push(format!("{what} was never measured")),
                },
            }
        }
        Ok(())
    }

    /// Frames until the editor has drawn and then stayed quiet for 30 frames (its window is up, its hub connected and the
    /// Explorer listed): the scene starts from rest. A frame that never settles fails the scene.
    fn settle(&mut self) -> villa::Result<()> {
        let (start, mut quiet) = (Instant::now(), 0u32);
        while quiet < 30 {
            if Instant::now() - start > SETTLE_FAILED_AFTER {
                return Err(villa::Error::invalid(
                    "The editor did not settle: it kept drawing, or never drew.",
                ));
            }
            if self.frame()? == 0 && self.stats.commits > 0 {
                quiet += 1;
            } else {
                quiet = 0;
            }
            stund::sleep_blocking(Duration::from_millis(5));
        }
        self.stats = Stats::default();
        Ok(())
    }
}

/// One scene, against a fresh root, hub, compositor and editor over a fixture of SHAPE.
fn run_scene(
    b: &saman::Blocking,
    name: &str,
    steps: &[Step],
    shape: Shape,
) -> villa::Result<Value> {
    let root = tempfile::Builder::new()
        .prefix("u")
        .tempdir()
        .map_err(|e| villa::Error::io("The bench's root was not made.").with_source(e))?;
    let p = |s: &str| root.path().join(s);
    for sub in ["h", "r", "s", "t", "proj", "w"] {
        eitri::fs::create_dir(b, p(sub)).map_err(|e| {
            villa::Error::io("A folder of the bench's root was not made.").with_source(e)
        })?;
    }
    eitri::fs::set_permissions(b, p("r"), std::fs::Permissions::from_mode(0o700))
        .map_err(|e| villa::Error::io("The runtime folder has no mode.").with_source(e))?;
    fixture(b, &p("proj"), shape)
        .map_err(|e| villa::Error::io("The fixture project was not made.").with_source(e))?;

    // the compositor: its socket is in its own folder, its clock is the driver's
    let control = p("w/control");
    let profile =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/ui/ritari/profiles/kwin.json");
    let run_dir = p("w");
    let socket_name = "wl";
    let args: Vec<&OsStr> = vec![
        "--socket".as_ref(),
        socket_name.as_ref(),
        "--control".as_ref(),
        control.as_ref(),
        "--profile".as_ref(),
        profile.as_ref(),
        "--clock".as_ref(),
        "manual".as_ref(),
        "--output".as_ref(),
        "1440x900@120".as_ref(),
        "--refresh-mhz".as_ref(),
        "120000".as_ref(),
    ];
    let mut compositor = TestChild::start(
        &bin("NH_RECORDER_BIN", "nh-recorder"),
        &args,
        &[(stig::SYSTEM_RUNTIME_VAR, run_dir.as_os_str())],
    )?;
    if compositor.read_line()? != "READY\n" {
        return Err(villa::Error::invalid("The compositor did not say READY."));
    }

    // the hub and the editor share one environment: nothing reaches the user's own home or runtime folder
    let strings: Vec<(String, OsString)> = vec![
        (stig::HOME_VAR.into(), p("h").into()),
        (stig::SYSTEM_RUNTIME_VAR.into(), p("r").into()),
        (stig::Xdg::State.var().into(), p("s").into()),
        (stig::Xdg::Data.var().into(), p("h/xd").into()),
        (stig::Xdg::Config.var().into(), p("h/xc").into()),
        (stig::Xdg::Cache.var().into(), p("h/xk").into()),
        ("TMPDIR".into(), p("t").into()),
        ("RATATOSKR_SUPERVISOR".into(), "none".into()),
    ];
    let mut env: Vec<(&str, &OsStr)> = strings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_os_str()))
        .collect();
    let pid = std::process::id().to_string();
    let hub = TestChild::start(
        &bin("RATATOSKR_BIN", "drgnx"),
        &[
            OsStr::new("serve"),
            OsStr::new("--foreground"),
            OsStr::new("--parent-pid"),
            OsStr::new(&pid),
        ],
        &env,
    )?;
    let wayland = run_dir.join(socket_name);
    env.push(("WAYLAND_DISPLAY", wayland.as_os_str()));
    let project = p("proj");
    // a file as the argument opens its folder as the project, and the file in the text pane
    let opened = match shape {
        Shape::Nested | Shape::Flat => project,
        Shape::Text => project.join(TEXT_FILE),
    };
    let editor = TestChild::start(
        Path::new(env!("CARGO_BIN_EXE_drgnx-editor")),
        &[opened.as_os_str()],
        &env,
    )?;

    let mut run = Run {
        b,
        control,
        editor_pid: u32::try_from(editor.pid())
            .map_err(|_| villa::Error::invalid("The editor's process id is negative."))?,
        seq: 0,
        stats: Stats::default(),
        measures: BTreeMap::new(),
        failures: Vec::new(),
    };
    let ran = run.settle().and_then(|()| run.exec(steps));
    let report = json!({
        "scene": name,
        "frames": run.stats.frames,
        "commits": run.stats.commits,
        "damaged_commits": run.stats.damaged,
        "frames_without_commit": run.stats.frames_without_commit,
        "measures": run.measures,
        "failures": run.failures,
    });
    // the children end before the fixture goes (the editor and the hub hold files of it)
    drop(editor);
    drop(hub);
    drop(compositor);
    eitri::fs::remove_dir_all(b, p("proj"))
        .map_err(|e| villa::Error::io("The fixture project was not removed.").with_source(e))?;
    ran?;
    Ok(report)
}

fn main() -> ExitCode {
    let ran = saman::entry(|b| -> villa::Result<bool> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("benches/ui/scenes");
        let wanted: Vec<String> = std::env::args()
            .skip(1)
            .filter(|a| !a.starts_with('-'))
            .collect();
        // the scenes and the fixture each needs
        let all = [
            ("ui_idle", Shape::Nested),
            ("ui_scroll_120", Shape::Flat),
            ("ui_scroll_text_120", Shape::Text),
        ];
        let mut ok = true;
        for (name, shape) in all {
            if !wanted.is_empty() && !wanted.iter().any(|w| w == name) {
                continue;
            }
            let text = eitri::fs::read_to_string(b, dir.join(format!("{name}.jsonl")))
                .map_err(|e| villa::Error::io("A scene file was not read.").with_source(e))?;
            let report = run_scene(b, name, &parse(&text)?, shape)?;
            ok &= report["failures"].as_array().is_some_and(Vec::is_empty);
            annall::cli_out(&report.to_string())?;
        }
        Ok(ok)
    })
    .and_then(|r| r);
    match ran {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            annall::cli_err(&format!("ui_scene: {e}")).unwrap_or_default();
            ExitCode::FAILURE
        }
    }
}
