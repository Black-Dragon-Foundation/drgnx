//! `recording start` and `recording stop`: a hub on a fresh root in record mode, and its end.  `spegill` stays the one
//! writer of a run's streams and manifest; these two only start and stop the hub, and `stop` fills `status`, `ended` and
//! `lint` of the manifest and writes `report.md`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::paths::Env;
use serde_json::{Value, json};

use super::RecordingCommand;
use crate::client::{self, Client};
use crate::folder::{Folder, Heard};

/// One `agents run` against the run's hub: a line of `runs.jsonl`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RunLine {
    pub script: String,
    pub exit: i64,
    pub session: Option<String>,
}

/// `complete` when the hub ended clean and every `agents run` against it exited 0, else `incomplete`.
pub(super) fn status_of(hub_clean: bool, runs: &[RunLine]) -> &'static str {
    if hub_clean && runs.iter().all(|r| r.exit == 0) {
        "complete"
    } else {
        "incomplete"
    }
}

/// The lines of RUN's `runs.jsonl` (none when there is no file); a line that does not parse is a failed run.
pub(super) fn read_runs(b: &saman::Blocking, run: &Path) -> Vec<RunLine> {
    let Ok(text) = eitri::fs::read_to_string(b, run.join("runs.jsonl")) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match serde_json::from_str::<Value>(l) {
            Ok(v) => RunLine {
                script: v["script"].as_str().unwrap_or("?").to_owned(),
                exit: v["exit"].as_i64().unwrap_or(1),
                session: v["session"].as_str().map(str::to_owned),
            },
            Err(_) => RunLine {
                script: "?".into(),
                exit: 1,
                session: None,
            },
        })
        .collect()
}

/// The manifest of RUN with `status`, `ended` and `lint` set: written whole again, through a temporary file. The hub
/// writes the manifest too while it runs; so this is only for a hub that has stopped (HUB_STOPPED), and the manifest
/// stays as it is otherwise.
pub(super) fn finish_manifest(
    b: &saman::Blocking,
    run: &Path,
    hub_stopped: bool,
    status: &str,
    ended: &str,
    lint: &[String],
) -> villa::Result<Value> {
    if !hub_stopped {
        return Err(villa::Error::invalid(
            "the hub still runs: the manifest is left to it",
        ));
    }
    let mut m = runstav::recording::read_manifest(b, run)?;
    m["status"] = json!(status);
    m["ended"] = json!(ended);
    m["lint"] = json!(lint);
    let text = serde_json::to_string_pretty(&m)
        .map_err(|e| villa::Error::invalid(e.to_string()).with_source(e))?
        + "\n";
    let tmp = run.join("manifest.json.tmp");
    eitri::fs::write(b, &tmp, text)?;
    eitri::fs::rename(b, &tmp, run.join("manifest.json"))?;
    Ok(m)
}

/// `start` fails when the hub's start log is silent this long (60 s, the old fixed bound, now a bound on the silence:
/// the wait goes on while the hub writes its start progress). The socket, the cap file, the log or the hub's end wake it.
const START_SILENCE: Duration = Duration::from_secs(60);

/// How long the watch on the hub's process lasts: the hub's end is a word for as long as the start can take (an hour is
/// no bound on the start, which the silence bound decides; it ends the watch thread of a command that never ends).
const START_CEILING: Duration = Duration::from_secs(3600);

/// The folder a run's hub is rooted at when `--root` names none: short, so its socket fits, and apart from the run
/// (the lint reads every file under the run).
fn default_root(env: &Env, name: &str) -> PathBuf {
    let tmp = env
        .absolute("TMPDIR")
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    tmp.join(format!("drgnx-rec-{}-{name}", env.uid))
}

/// The caps as `DRGNX_RECORD_CAPS` (a JSON object), none when no cap is set.
fn caps_json(usd: Option<f64>, weekly: Option<f64>, minutes: Option<u64>) -> Option<String> {
    let mut o = serde_json::Map::new();
    if let Some(v) = usd {
        o.insert("usd".into(), json!(v));
    }
    if let Some(v) = weekly {
        o.insert("weekly_pct".into(), json!(v));
    }
    if let Some(v) = minutes {
        o.insert("minutes".into(), json!(v));
    }
    (!o.is_empty()).then(|| Value::Object(o).to_string())
}

fn fail(what: &str, why: impl std::fmt::Display) -> i32 {
    annall::err_line(&format!("drgnx recording {what}: {why}"));
    1
}

/// `recording start`: the exit code.
pub(super) fn start(b: &saman::Blocking, env: &Env, cmd: &RecordingCommand) -> i32 {
    let RecordingCommand::Start {
        name,
        cap_usd,
        cap_weekly,
        max_minutes,
        root,
        mock,
    } = cmd
    else {
        return fail("start", "not a start command");
    };
    let run = super::run_dir(name, env);
    if eitri::fs::present(b, &run) {
        return fail("start", format!("{} already exists", run.display()));
    }
    let root = root.clone().unwrap_or_else(|| default_root(env, name));
    let held = eitri::fs::read_dir(b, &root).is_ok_and(|mut d| d.next().is_some());
    if held {
        return fail(
            "start",
            format!("the hub root {} is not empty", root.display()),
        );
    }
    let hub_env = match runstav::paths::rooted(b, &root, env) {
        Ok(e) => e,
        Err(e) => return fail("start", e),
    };
    if let Err(e) = eitri::fs::create_dir_all(b, &run)
        .map_err(|e| e.to_string())
        .and_then(|()| {
            eitri::fs::write(b, run.join("root.txt"), format!("{}\n", root.display()))
                .map_err(|e| e.to_string())
        })
    {
        return fail("start", e);
    }
    let mut vars: Vec<(OsString, OsString)> = hub_env
        .vars
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    vars.push(("DRGNX_RECORD".into(), run.clone().into_os_string()));
    vars.push((
        "DRGNX_RECORD_PROVENANCE".into(),
        if *mock { "mock" } else { "live" }.into(),
    ));
    if let Some(caps) = caps_json(*cap_usd, *cap_weekly, *max_minutes) {
        vars.push(("DRGNX_RECORD_CAPS".into(), caps.into()));
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return fail("start", format!("cannot find this program: {e}")),
    };
    let spec = draugr::Spec {
        program: exe,
        args: ["serve", "--supervisor", "self"]
            .iter()
            .map(OsString::from)
            .collect(),
        env: vars,
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: true,
    };
    let opts = draugr::Opts {
        stdout: draugr::Redirect::Null,
        stderr: draugr::Redirect::Null,
        ..draugr::Opts::default()
    };
    let log_dir = crate::start_wait::log_dir(&hub_env);
    let start_log = crate::start_wait::StartLog::mark(b, log_dir.clone());
    let child = match draugr::spawn_direct(b, &spec, &opts) {
        Ok(c) => c,
        Err(e) => return fail("start", format!("the hub did not start: {e}")),
    };
    if let Err(e) = eitri::fs::write(b, run.join("hub.pid"), format!("{}\n", child.id())) {
        return fail("start", e);
    }
    let socket = runstav::paths::socket_path(b, &hub_env);
    // the hub's socket (or its cap file) coming is the OS's word; so is the hub's end. Made before the first look.
    let cap = socket.with_extension("cap");
    // the hub's log (its start's progress lines) wakes the wait too: the watch is on the hub's root, which holds the
    // socket's folder and the log's (`rooted`, above)
    let watch = match Folder::toward_under(
        &root,
        &[&socket, &cap],
        Some(&log_dir),
        Some((i32::try_from(child.id()).unwrap_or(0), START_CEILING)),
    ) {
        Ok(w) => w,
        Err(e) => return fail("start", e),
    };
    let mut child = Some(child);
    let silent = crate::start_wait::await_progress(
        &mut || {
            client::ping(b, &socket, Duration::from_millis(500))
                .pid()
                .is_some()
        },
        &mut child,
        START_SILENCE,
        true,
        &stund::real::instant,
        &mut || start_log.seen(b),
        &mut FolderWake { b, watch: &watch },
    );
    match silent {
        Ok(()) => {
            annall::out_line(&format!(
                "recording {name}: run {}, hub root {}",
                run.display(),
                root.display()
            ));
            0
        }
        Err(s) => match s.ended {
            Some(status) => fail("start", format!("the hub ended at once ({status})")),
            None => fail(
                "start",
                format!(
                    "the hub did not answer and was silent for {} s{}",
                    START_SILENCE.as_secs(),
                    s.last
                        .map_or_else(String::new, |l| format!(" (its last line: {l})"))
                ),
            ),
        },
    }
}

/// The wait's wake: a word from the watched folder (the socket, the cap file, the hub's log) or the end of the hub.
struct FolderWake<'a> {
    b: &'a saman::Blocking,
    watch: &'a Folder,
}

impl crate::supervise::Wake for FolderWake<'_> {
    fn wake(&mut self, _what: crate::supervise::For<'_>, within: Duration) -> bool {
        self.watch.word(self.b, within) != Heard::Bound
    }
}

/// `recording stop NAME`: the exit code.
pub(super) fn stop(b: &saman::Blocking, env: &Env, name: &str) -> i32 {
    let Some(run) = super::find_run(b, name, env) else {
        return fail("stop", format!("no recording named {name}"));
    };
    let root = match super::run_root(b, &run) {
        Ok(r) => r,
        Err(e) => return fail("stop", e),
    };
    let hub_env = match runstav::paths::rooted(b, &root, env) {
        Ok(e) => e,
        Err(e) => return fail("stop", e),
    };
    let socket = runstav::paths::socket_path(b, &hub_env);
    // a hub that is not answering now was killed (or never ran): the run is what its streams hold
    let answered = client::ping(b, &socket, Duration::from_secs(2))
        .pid()
        .is_some();
    let spend = answered
        .then(|| {
            Client::user_at(b, &socket, Duration::from_secs(5))
                .and_then(|mut c| c.call("spend", json!({}), Duration::from_secs(5)))
                .ok()
        })
        .flatten()
        .and_then(|v| v["cost"].as_f64());
    let stopped = crate::supervise::stop(b, &hub_env, Duration::from_secs(30));
    let runs = read_runs(b, &run);
    let status = status_of(answered && stopped == 0, &runs);
    let lint: Vec<String> = match runstav::recording::lint_run(b, &run) {
        Ok(f) => f.iter().map(ToString::to_string).collect(),
        Err(e) => return fail("stop", e),
    };
    let ended = stund::rfc3339(eykt::clock::wall_secs() as u64);
    if let Err(e) = finish_manifest(b, &run, stopped == 0, status, &ended, &lint) {
        return fail("stop", e);
    }
    let mut facts = super::report::gather(b, &run);
    facts.name = run
        .file_name()
        .map_or_else(|| name.to_owned(), |n| n.to_string_lossy().into_owned());
    facts.status = status.to_owned();
    facts.spend = spend;
    facts.runs = runs
        .iter()
        .map(|r| json!({"script": r.script, "exit": r.exit, "session": r.session}))
        .collect();
    facts.lint = lint.clone();
    if let Err(e) = eitri::fs::write(b, run.join("report.md"), super::report::render(&facts)) {
        return fail("stop", e);
    }
    for f in &lint {
        annall::out_line(&format!("{}: {f}", run.display()));
    }
    i32::from(!lint.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(exit: i64) -> RunLine {
        RunLine {
            script: "standard.toml".into(),
            exit,
            session: Some("a1".into()),
        }
    }

    // Pattern D (pure): `complete` needs a clean hub and every run at 0.
    #[test]
    fn status_is_complete_only_for_a_clean_hub_and_clean_runs() {
        assert_eq!(status_of(true, &[line(0), line(0)]), "complete");
        assert_eq!(status_of(true, &[]), "complete");
        assert_eq!(status_of(true, &[line(0), line(1)]), "incomplete");
        assert_eq!(status_of(false, &[line(0)]), "incomplete");
    }

    // Pattern D (files in a temp dir): the lines come from the file; a bad line is a failed run.
    #[test]
    fn the_run_lines_are_read_and_a_bad_one_is_a_failure() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(read_runs(b, dir.path()), vec![]);
            eitri::fs::write(
                b,
                dir.path().join("runs.jsonl"),
                "{\"script\":\"a.toml\",\"exit\":0,\"session\":\"s1\"}\nnot json\n",
            )
            .unwrap();
            let runs = read_runs(b, dir.path());
            assert_eq!(runs.len(), 2);
            assert_eq!(runs[0].script, "a.toml");
            assert_eq!(runs[0].session.as_deref(), Some("s1"));
            assert_eq!(runs[1].exit, 1, "{runs:?}");
        })
        .unwrap();
    }

    // Pattern D (files in a temp dir): stop fills what the hub left open, and keeps the rest of the manifest.
    #[test]
    fn stop_fills_status_ended_and_lint_in_the_manifest() {
        saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        eitri::fs::write(b,
            dir.path().join("manifest.json"),
            r#"{"format":"drgnx-recording","version":1,"status":"incomplete","started":"2026-12-06T10:00:00Z","provenance":"mock"}"#,
        )
        .unwrap();
        let m = finish_manifest(b,
            dir.path(),
            true,
            "complete",
            "2026-12-06T10:05:00Z",
            &["llm.jsonl:1: key-prefix (sk-o…)".into()],
        )
        .unwrap();
        assert_eq!(m["status"], "complete");
        assert_eq!(m["ended"], "2026-12-06T10:05:00Z");
        assert_eq!(m["lint"][0], "llm.jsonl:1: key-prefix (sk-o…)");
        assert_eq!(m["provenance"], "mock");
        let read: Value = serde_json::from_str(
            &eitri::fs::read_to_string(b, dir.path().join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(read, m);
    }).unwrap();
    }

    // Pattern D (files in a temp dir): the hub writes the manifest while it runs. When it did not stop, `stop` does not
    // write it as well: that would be two writers of one file in two processes.
    #[test]
    fn stop_leaves_the_manifest_to_a_hub_that_did_not_stop() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let text = r#"{"format":"drgnx-recording","version":1,"status":"incomplete"}"#;
            let file = dir.path().join("manifest.json");
            eitri::fs::write(b, &file, text).unwrap();
            let e = finish_manifest(
                b,
                dir.path(),
                false,
                "complete",
                "2026-12-06T10:05:00Z",
                &[],
            )
            .expect_err("the hub still runs");
            assert!(e.to_string().contains("still runs"), "{e}");
            assert_eq!(eitri::fs::read_to_string(b, &file).unwrap(), text);
            assert!(!eitri::fs::present(b, dir.path().join("manifest.json.tmp")));
        })
        .unwrap();
    }
}
