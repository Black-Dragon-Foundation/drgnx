//! Running one scenario: every verb of the format (docs/develop/runtime.md).

use crate::evidence::{keep_evidence, kept_files};
use crate::hub::{self, Conn, Hub, Root, StartSpec, client_proof, hub_proof, random_hex};
use crate::matcher::{self, Captures};
use crate::scenario::{Scenario, Step};
use draugr::StdChild as Child;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use stofn::proc::{Command, Io};
use stund::Instant;

#[derive(Clone)]
pub struct Config {
    pub hub_bin: PathBuf,
    /// The scenarios' directory, absolute (`$SCENARIOS`: fixtures beside the rows).
    pub scenarios: PathBuf,
    /// Where a failed row keeps its evidence: `<evidence>/<row name, `/` as `-`>/`, whole files (see [`keep_evidence`]).
    pub evidence: PathBuf,
    /// The run's row watchdog ([`crate::watchdog`]): each step is told to it, so a row that passes its bound in a
    /// step is named with that step (none: no watchdog, as in a unit test).
    pub watch: Option<crate::watchdog::Watch>,
}

pub struct Runner<'a> {
    cfg: &'a Config,
    hubs: Vec<Hub>,
    conns: BTreeMap<String, Conn>,
    spawned: BTreeMap<String, Child>,
    /// The runners this row plays (`runner_listen`): each one's socket, which the hub dials.
    runner_links: BTreeMap<String, std::os::unix::net::UnixListener>,
    /// The connections of `http` steps.
    http: BTreeMap<String, crate::http::Exchange>,
    caps: Captures,
    perf: &'a mut Vec<(String, Vec<f64>)>,
    started: usize,
    /// The root a `root` step made: later `run` and `start` steps with no hub use it, and what `ensure` starts there
    /// is stopped with the scenario.
    active_root: Option<Arc<Root>>,
    /// What the `journal` steps have written as the editor.
    editor: Editor,
    /// The scenario's `bound_s`, for the failure that says it ran out ([`Runner::cut`]).
    bound_s: u64,
    /// When the whole bound ends: the steps end before it ([`crate::scenario::waits_s`]), a failure's questions by it.
    bound_end: stund::real::Instant,
    /// How far the `measure` that failed last had come, for the same failure.
    repeats: Option<String>,
    /// [`Runner::end`] ran: its hubs, helpers and containers are gone.
    ended: bool,
}

type R<T = ()> = Result<T, String>;

/// An error when the row's time is over: WHAT does not start.
fn in_time(what: &str) -> R {
    if hub::row_is_over() {
        return Err(format!("{what} was not started"));
    }
    Ok(())
}

/// The editor the `journal` steps play: the one writer of its journals, so its numbers are its own.
#[derive(Default)]
struct Editor {
    /// The writer this run of the editor made for itself: random, at its first edit.
    writer: Option<skra::WriterId>,
    /// The number of the next event of the editor's writer.
    seq: u64,
    /// The last text event written for each document the hub has not given parents for yet.
    last: BTreeMap<u64, skra::EventId>,
}

/// Longest first, so `$SOCKET_DIR` is not read as `$SOCKET` and `_DIR`.
const VAR_NAMES: [&str; 15] = [
    "HUB_BIN",
    "BACKEND_SOCKET",
    "SCENARIOS",
    "SOCKET_DIR",
    "HARNESS_PID",
    "SOCKET",
    "CONFIG",
    "STATE",
    "MOCK",
    "ROOT",
    stig::HOME_VAR,
    "DATA",
    "LOCK",
    "CAP",
    "RUN",
];

/// The variables whose value is a path in the scenario's root (`$ROOT $SOCKET $LOCK …`): they exist once a root does.
const ROOT_VARS: [&str; 11] = [
    "BACKEND_SOCKET",
    "SOCKET_DIR",
    "SOCKET",
    "CONFIG",
    "STATE",
    "ROOT",
    stig::HOME_VAR,
    "DATA",
    "LOCK",
    "CAP",
    "RUN",
];

/// The first root variable (`ROOT_VARS`) a string anywhere in OBJ names, by the longest-first reading `subst_str` uses.
fn root_variable_in(obj: &Map<String, Value>) -> Option<&'static str> {
    fn in_value(v: &Value) -> Option<&'static str> {
        match v {
            Value::String(s) => s.match_indices('$').find_map(|(i, _)| {
                let rest = &s[i + 1..];
                VAR_NAMES
                    .iter()
                    .find(|n| rest.starts_with(**n))
                    .and_then(|n| ROOT_VARS.iter().find(|r| *r == n).copied())
            }),
            Value::Array(a) => a.iter().find_map(in_value),
            Value::Object(o) => o.values().find_map(in_value),
            _ => None,
        }
    }
    obj.values().find_map(in_value)
}

/// Run `scenario`; the error says which step failed and why, and (a row not `pending`) when each step ran and how
/// long it took, with the end of each hub's logs: what a red that will not come again needs, kept before every hub,
/// helper and root is gone.
pub(crate) fn run_scenario(
    b: &saman::Blocking,
    cfg: &Config,
    s: &Scenario,
    perf: &mut Vec<(String, Vec<f64>)>,
) -> R {
    let mut r = Runner::new(cfg, s, perf);
    let ran = r.scenario(b, s);
    r.end(b);
    ran
}

impl<'a> Runner<'a> {
    /// The runner of the row S; its time starts now.
    fn new(cfg: &'a Config, s: &Scenario, perf: &'a mut Vec<(String, Vec<f64>)>) -> Runner<'a> {
        let now = stund::real::instant();
        hub::row_waits_until(now + Duration::from_secs(crate::scenario::waits_s(s.bound_s)));
        Runner {
            cfg,
            hubs: vec![],
            conns: BTreeMap::new(),
            spawned: BTreeMap::new(),
            runner_links: BTreeMap::new(),
            http: BTreeMap::new(),
            caps: Captures::default(),
            perf,
            started: 0,
            active_root: None,
            editor: Editor::default(),
            repeats: None,
            bound_s: s.bound_s,
            bound_end: now + Duration::from_secs(s.bound_s),
            ended: false,
        }
    }
}

impl Runner<'_> {
    /// The scenario's steps, then its hubs' stall check: [`run_scenario`]'s result, before [`Runner::end`].
    fn scenario(&mut self, b: &saman::Blocking, s: &Scenario) -> R {
        let r = self;
        let start = Instant::now();
        let mut timing = Vec::new();
        for (i, step) in s.steps.iter().enumerate() {
            if let Some(w) = &r.cfg.watch {
                // a watchdog that ended (it ends the run) hears nothing more
                drop(w.send(crate::watchdog::Note::Step {
                    n: i + 1,
                    verb: step.verb.clone(),
                }));
            }
            let at = start.elapsed();
            let ran = in_time("the step").and_then(|()| r.step(b, step));
            let ran = ran.map_err(|e| r.cut(e));
            timing.push(format!(
                "  {:>3} {:<16} at {:>7} ms, took {:>6} ms",
                i + 1,
                step.verb,
                at.as_millis(),
                (start.elapsed() - at).as_millis()
            ));
            if let Err(e) = ran {
                let mut why = format!("step {} ({}): {e}", i + 1, step.verb);
                if s.pending.is_none() {
                    // the steps are over: the part of the bound that was kept from them is for the questions
                    hub::row_waits_until(r.bound_end);
                    why.push_str(&r.failure_notes(b, &timing));
                    // the row's own questions first: those of the evidence take what is left of the time
                    why.push_str(&r.failure_answers(b, &s.on_failure));
                    why.push_str(&r.failure_state(b));
                    why.push_str(&r.failure_evidence(b, &s.name));
                }
                return Err(why);
            }
        }
        // a hub that held a runtime thread with a task fails the scenario, even when every step passed
        let roots = r.hubs.iter().map(|h| &h.root).chain(r.active_root.as_ref());
        for root in roots {
            if let Some(said) = hub::stalls(b, root) {
                return Err(format!("a hub stalled: {said}"));
            }
        }
        Ok(())
    }
}

/// How many lines of each hub's logs a failure keeps.
const FAILURE_LOG_LINES: usize = 60;

/// What the hub's threads are doing (state letter, kernel wait channel, name) and the machine's load, for a failure
/// that names a silent hub: an expect that sees nothing within its real time is either a hub that waits on something
/// or a machine too busy to run it, and these lines tell which.  Best effort: nothing where `/proc` is not there.
fn proc_waits(b: &saman::Blocking, pid: u32) -> String {
    let mut out = String::new();
    if let Ok(load) = eitri::fs::read_sys_to_string(b, "/proc", "/proc/loadavg") {
        out.push_str(&format!("load average: {}\n", load.trim()));
    }
    let read = |p: String| {
        eitri::fs::read_sys_to_string(b, "/proc", p)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let Ok(tasks) = eitri::fs::read_dir(b, format!("/proc/{pid}/task")) else {
        return out;
    };
    let mut rows: Vec<String> = tasks
        .flatten()
        .map(|t| {
            let dir = t.path();
            let stat = read(format!("{}/stat", dir.display()));
            let state = stat
                .rsplit_once(") ")
                .and_then(|(_, rest)| rest.chars().next())
                .unwrap_or('?');
            format!(
                "  thread {} {} state {state} wchan {}",
                t.file_name().to_string_lossy(),
                read(format!("{}/comm", dir.display())),
                read(format!("{}/wchan", dir.display()))
            )
        })
        .collect();
    rows.sort();
    out.push_str(&rows.join("\n"));
    out
}

/// How long a failure waits for a hub's dump, at most.
const FAILURE_DUMP: Duration = Duration::from_secs(5);
/// How long a failure waits for a hub to name its services, at most.
const FAILURE_SERVICES: Duration = Duration::from_secs(2);
/// Between two states of a service at a hub's start. The hub itself gives a service 30 s for its hello, then says it is
/// down: a shorter wait here fails a row for a slow disk that the hub bears.
const SERVICE_STEP: Duration = Duration::from_secs(35);

/// H's answer to `services/list`, asked on a connection of its own; the connect and the answer wait WITHIN each.
fn ask_services(b: &saman::Blocking, h: &Hub, within: Duration) -> Result<Value, String> {
    let mut conn = Conn::open(b, &h.socket, within)?;
    let mut caps = Captures::default();
    Runner::do_hello(b, &mut conn, &h.cap(), &HelloSpec::user(), &mut caps, None)?;
    let id = conn.next_id;
    conn.send_line(
        &json!({"id": id, "method": "services/list"}).to_string(),
        true,
    )?;
    conn.expect(b, &json!({"id": id}), within, &mut caps)
}

/// The jobs service's own dump, waited for at most WITHIN: the hub's dump, which SAID (the answer of `debug stacks`)
/// names, says where it will be, and the service can write it after the hub has its own. Empty when it is there or none
/// is named; else the line of the failure that says it did not come.
fn await_service_dump(b: &saman::Blocking, said: &str, within: Duration) -> String {
    let hubs = said
        .lines()
        .find_map(|l| l.split_once("state is in "))
        .map(|(_, path)| eitri::fs::read_to_string(b, path.trim()).unwrap_or_default())
        .unwrap_or_default();
    let Some(theirs) = hubs
        .lines()
        .find_map(|l| l.strip_prefix("its own dump: "))
        .map(|p| Path::new(p.trim()))
        .filter(|p| p.is_absolute())
    else {
        return String::new();
    };
    let begun = stund::real::instant();
    loop {
        // the watch is made before the look, so a file made in between is never missed
        let folder = watch_near(b, theirs);
        if eitri::fs::present(b, theirs) {
            return String::new();
        }
        let left = within.saturating_sub(stund::real::instant().saturating_duration_since(begun));
        match folder {
            Ok(folder) if !left.is_zero() => {
                folder.word(b, Some(left));
            }
            _ => break,
        }
    }
    format!(
        "\nthe service's dump {}, which the hub's dump names, did not come within the failure's wait",
        theirs.display()
    )
}

impl Runner<'_> {
    /// The step's failure E, and that the scenario's bound ran out when it did, with how far a `measure` had come. The one
    /// place that says so: whichever wait, step or repeat met the end first only fails.
    fn cut(&mut self, e: String) -> String {
        let repeats = self.repeats.take().unwrap_or_default();
        if !hub::row_is_over() {
            return e;
        }
        format!(
            "the scenario's bound of {} s ran out{repeats} (\"bound_s\" in its header): {e}",
            self.bound_s
        )
    }

    /// The steps' TIMING and the end of each hub's logs (its stderr and its own `hub-*.jsonl`), for a failure. It asks
    /// nothing of a hub.
    fn failure_notes(&self, b: &saman::Blocking, timing: &[String]) -> String {
        let mut notes = format!(
            "\nthe steps (from the scenario's start):\n{}",
            timing.join("\n")
        );
        for h in &self.hubs {
            notes.push_str(&format!(
                "\nhub {} (pid {}), its stderr's last lines:\n{}\nits log's last lines:\n{}\nwhat it waits on:\n{}",
                h.name,
                h.pid,
                h.log_tail_n(b, FAILURE_LOG_LINES),
                h.jsonl_tail_n(b, FAILURE_LOG_LINES),
                proc_waits(b, h.pid)
            ));
            // an agent that the hub waits for says here where it stood, before any question lets time pass
            for pid in hub::programs(b, h.pid) {
                notes.push_str(&format!(
                    "\na program that hub {} started (pid {pid}), what it waits on:\n{}",
                    h.name,
                    proc_waits(b, pid)
                ));
            }
            notes.push_str(&format!(
                "\nhub {}: its last warnings and errors:\n{}",
                h.name,
                h.jsonl_problems_n(b, FAILURE_LOG_LINES)
            ));
        }
        notes
    }

    /// What a failure takes after the row's own questions: each live hub's services and dump, the files and processes of
    /// the row, and the evidence of its roots.
    fn failure_evidence(&mut self, b: &saman::Blocking, name: &str) -> String {
        let mut notes = String::new();
        // a hub that ended has nothing to say, and its environment now finds the hub that took its place
        let live: Vec<usize> = (0..self.hubs.len())
            .filter(|&i| self.hubs[i].exited().is_none())
            .collect();
        for h in live.into_iter().map(|i| &self.hubs[i]) {
            notes.push_str(&self.service_waits(b, h));
            // before the evidence is copied: the dumps are files of it
            notes.push_str(&self.failure_dump(b, h));
        }
        // the files the row's helpers kept (a mock agent's `--log`, the recording's replay misses): gone with the root
        // once the row fails, so they are read here
        if let Some(root) = self.current_root(None).ok().flatten() {
            notes.push_str(&kept_files(b, root.path()));
        }
        // the processes the row spawned as connections (`spawn_conn`, a bridge): their stderr, which goes to the root,
        // and what each waits on, so a child that never answered says where it stood
        let root = self.current_root(None).ok().flatten();
        for (name, conn) in &self.conns {
            let Some(pid) = conn.child_pid() else {
                continue;
            };
            let err = root
                .as_ref()
                .map(|r| r.path().join(format!("spawn-conn-{name}.err")))
                .and_then(|p| eitri::fs::read_to_string(b, &p).ok())
                .unwrap_or_default();
            let lines: Vec<&str> = err.lines().collect();
            let from = lines.len().saturating_sub(FAILURE_LOG_LINES);
            notes.push_str(&format!(
                "\nconnection {name} (pid {pid}), its stderr's last lines:\n{}\nwhat it waits on:\n{}",
                lines[from..].join("\n"),
                proc_waits(b, pid)
            ));
        }
        // the whole logs of every hub the row started and the stderr of every process it spawned, as files that outlive
        // the root
        let mut roots: Vec<Arc<Root>> = self.hubs.iter().map(|h| Arc::clone(&h.root)).collect();
        roots.extend(self.active_root.clone());
        roots.dedup_by(|a, c| a.path() == c.path());
        for (i, root) in roots.iter().enumerate() {
            let row = if roots.len() > 1 {
                format!("{name}-{}", i + 1)
            } else {
                name.to_owned()
            };
            notes.push_str(&keep_evidence(b, root.path(), &row, &self.cfg.evidence));
        }
        notes
    }

    /// Each live hub's answer to `agents/list` at a failure, on a new connection (no answer is said, and is evidence too).
    /// The question, its connect too, takes at most half of what is left of the row's bound, so that the dump and the
    /// evidence are still taken.
    fn failure_state(&mut self, b: &saman::Blocking) -> String {
        // a hub that ended has nothing to say
        let live: Vec<usize> = (0..self.hubs.len())
            .filter(|&i| self.hubs[i].exited().is_none())
            .collect();
        let mut out = String::new();
        for i in live {
            let within = self.failure_wait(Duration::from_millis(FAILURE_ASK_MS));
            hub::row_waits_until(stund::real::instant() + within);
            let answer = ask_sessions(b, &self.hubs[i], within)
                .unwrap_or_else(|e| format!("no answer: {e}"));
            hub::row_waits_until(self.bound_end);
            let cut: String = answer.chars().take(FAILURE_ANSWER_CHARS).collect();
            out.push_str(&format!(
                "\nhub {}: agents/list at the failure: {cut}",
                self.hubs[i].name
            ));
        }
        out
    }

    /// The hub's answers to the row's `on_failure` ASKS, each sent on its connection (default `c`) and waited for
    /// [`FAILURE_ASK_MS`] by its id; an ask that cannot be sent or is not answered says so.
    fn failure_answers(&mut self, b: &saman::Blocking, asks: &[Map<String, Value>]) -> String {
        let mut out = String::new();
        for a in asks {
            let idx = self.hub_index(None).ok();
            let json = self.subst(b, idx, &a["json"], true);
            let name = str_of(a, "conn").unwrap_or("c").to_string();
            let what = json
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            let answer = match self.conns.get_mut(&name) {
                None => format!("no connection named {name:?}"),
                Some(conn) => match conn.send_line(&json.to_string(), true) {
                    Err(e) => format!("not sent: {e}"),
                    Ok(()) => {
                        let mut caps = Captures::default();
                        match conn.expect(
                            b,
                            &json!({"id": json["id"]}),
                            Duration::from_millis(FAILURE_ASK_MS),
                            &mut caps,
                        ) {
                            Ok(v) => v.to_string(),
                            Err(e) => format!("no answer: {e}"),
                        }
                    }
                },
            };
            let cut: String = answer.chars().take(FAILURE_ANSWER_CHARS).collect();
            out.push_str(&format!("\non failure, {what} answered: {cut}"));
        }
        out
    }
}

/// H's answer to `agents/list`, asked on a connection of its own; the connect and the answer wait WITHIN each.
fn ask_sessions(b: &saman::Blocking, h: &Hub, within: Duration) -> Result<String, String> {
    let mut conn = Conn::open(b, &h.socket, within)?;
    let mut caps = Captures::default();
    Runner::do_hello(b, &mut conn, &h.cap(), &HelloSpec::user(), &mut caps, None)?;
    let id = conn.next_id;
    conn.send_line(
        &json!({"id": id, "method": "agents/list"}).to_string(),
        true,
    )?;
    let reply = conn.expect(b, &json!({"id": id}), within, &mut caps)?;
    Ok(reply.to_string())
}

/// How long a failure waits for each `on_failure` answer.
const FAILURE_ASK_MS: u64 = 3000;
/// How much of each `on_failure` answer a failure keeps.
const FAILURE_ANSWER_CHARS: usize = 6000;

impl Runner<'_> {
    /// The scenario's end: its connections closed, its hubs (and those `ensure` started detached in its roots) stopped,
    /// its helpers killed and reaped, and the containers its runs and hubs left in its roots' podman stores removed.
    /// [`run_scenario`] calls it on every path; the drop only reports a runner that was not ended.
    fn end(&mut self, b: &saman::Blocking) {
        self.conns.clear();
        for h in &mut self.hubs {
            h.terminate();
        }
        // hubs `ensure` started detached, in the roots of this scenario
        for h in &self.hubs {
            hub::stop_detached(b, &h.root);
        }
        if let Some(r) = &self.active_root {
            hub::stop_detached(b, r);
        }
        for c in self.spawned.values_mut() {
            // a helper that already exited is the usual case at the end of a scenario
            annall::done(c.kill(), "end a spawned helper");
            annall::done(c.wait(), "reap a spawned helper");
        }
        // the containers the scenario's runs and hubs left in its roots' podman stores
        let mut roots: Vec<&Arc<hub::Root>> = self.hubs.iter().map(|h| &h.root).collect();
        roots.extend(&self.active_root);
        for (i, r) in roots.iter().enumerate() {
            if !roots[..i].iter().any(|o| Arc::ptr_eq(o, r)) {
                hub::remove_containers(b, r);
            }
        }
        self.ended = true;
    }
}

impl Drop for Runner<'_> {
    /// No blocking work here: [`Runner::end`] does it. A runner dropped without its end left its hubs, helpers and
    /// containers behind: that is reported, and in a debug build (the harness's own tests) it panics, unless the
    /// thread already unwinds.
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        annall::err_line(
            "domr: a scenario's runner was dropped without its end: its hubs, helpers and containers stay",
        );
        if cfg!(debug_assertions) && !std::thread::panicking() {
            panic!("a scenario's runner was dropped without Runner::end");
        }
    }
}

fn str_of<'a>(o: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    o.get(k).and_then(Value::as_str)
}

/// Whether FD can be read from, or accepted from, now or within WITHIN: `poll(2)`, ended by the descriptor.
fn readable(fd: std::os::fd::RawFd, within: Duration) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = i32::try_from(within.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: one valid pollfd, the count is 1.
    unsafe { libc::poll(&mut p, 1, ms) > 0 }
}

/// The OS's word on the folder that holds PATH, or on the nearest folder above it that exists (the file, or the folder it
/// is in, may not be made yet). Made before the look at the file, so a change in between is never missed.
pub(crate) fn watch_near(
    b: &saman::Blocking,
    path: &Path,
) -> crate::wait::Res<crate::wait::Folder> {
    let mut dir = path.parent();
    while let Some(d) = dir {
        if eitri::fs::is_dir(b, d) {
            return crate::wait::Folder::of(&[d.to_path_buf()]);
        }
        dir = d.parent();
    }
    Err(format!("{}: no folder to watch", path.display()))
}

/// PATH, or, when its last component has `*` or `?`, the first entry of its directory (in name order) that matches it;
/// a pattern that matches nothing stays as it is (a file that does not exist).
fn glob_file(b: &saman::Blocking, path: &str) -> String {
    let p = Path::new(path);
    let (Some(dir), Some(name)) = (p.parent(), p.file_name().and_then(|n| n.to_str())) else {
        return path.to_string();
    };
    if !name.contains(['*', '?']) {
        return path.to_string();
    }
    let mut hits: Vec<String> = eitri::fs::read_dir(b, dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| crate::scenario::glob(name, n))
        .collect();
    hits.sort();
    hits.first().map_or_else(
        || path.to_string(),
        |n| dir.join(n).to_string_lossy().into_owned(),
    )
}

/// V with each `{"$repeat": TEXT, "times": N}` replaced by TEXT N times (a long string without a long row).
fn repeat(v: &Value) -> R<Value> {
    Ok(match v {
        Value::Object(o) if o.contains_key("$repeat") => {
            let text = str_of(o, "$repeat").ok_or("\"$repeat\" is a string")?;
            let n = o
                .get("times")
                .and_then(Value::as_u64)
                .ok_or("\"$repeat\" needs \"times\"")?;
            Value::String(text.repeat(n as usize))
        }
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| Ok((k.clone(), repeat(x)?)))
                .collect::<R<_>>()?,
        ),
        Value::Array(a) => Value::Array(a.iter().map(repeat).collect::<R<_>>()?),
        other => other.clone(),
    })
}

fn ms(o: &Map<String, Value>, k: &str, default: u64) -> Duration {
    Duration::from_millis(o.get(k).and_then(Value::as_u64).unwrap_or(default))
}

fn signal_number(name: &str) -> R<i32> {
    let n = name.trim_start_matches("SIG");
    Ok(match n {
        "TERM" => libc::SIGTERM,
        "KILL" => libc::SIGKILL,
        "STOP" => libc::SIGSTOP,
        "CONT" => libc::SIGCONT,
        "INT" => libc::SIGINT,
        "HUP" => libc::SIGHUP,
        "QUIT" => libc::SIGQUIT,
        "USR1" => libc::SIGUSR1,
        "USR2" => libc::SIGUSR2,
        _ => return Err(format!("unknown signal {name}")),
    })
}

/// A process's start time as the system prints it (to tell a pid reused later from the process captured).
pub fn start_time(b: &saman::Blocking, pid: u32) -> Option<String> {
    if let Ok(stat) = eitri::fs::read_sys_to_string(b, "/proc", format!("/proc/{pid}/stat")) {
        let after = stat.rsplit_once(')')?.1;
        return after.split_whitespace().nth(19).map(str::to_string);
    }
    let out = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output(b)
        .ok()?;
    let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!t.is_empty()).then_some(t)
}

/// Whether `schema` (a property of `root`'s, `$ref`s resolved against its `$defs`) takes a list: then the wrong type
/// `bad_params` sends is `true`, else `[]`.
fn accepts_array(root: &Value, schema: &Value) -> bool {
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        let name = r.trim_start_matches("#/$defs/");
        return accepts_array(root, &root["$defs"][name]);
    }
    let typed = match schema.get("type") {
        Some(Value::String(t)) => t == "array",
        Some(Value::Array(ts)) => ts.iter().any(|t| t == "array"),
        _ => false,
    };
    typed
        || ["anyOf", "oneOf"].iter().any(|k| {
            schema
                .get(*k)
                .and_then(Value::as_array)
                .is_some_and(|alts| alts.iter().any(|a| accepts_array(root, a)))
        })
}

/// The value at PATH in V: `$` or empty is V; otherwise dot-separated object keys and array indexes (`a.0.b`, a leading
/// `$.` allowed).
fn json_at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let path = path.strip_prefix('$').unwrap_or(path);
    path.split('.')
        .filter(|s| !s.is_empty())
        .try_fold(v, |cur, seg| match cur {
            Value::Array(a) => seg.parse::<usize>().ok().and_then(|i| a.get(i)),
            other => other.get(seg),
        })
}

/// SQL's rows as JSON: an array of arrays, each value an integer, a real, a string or null (a blob as null).
fn query_rows(db: &urdr::Connection, sql: &str) -> urdr::Result<Value> {
    urdr::query_json(db, sql)
}

/// PATH given to (UID, GID): root does it itself, anyone else through passwordless `$SUDO -n chown`.
fn chown(b: &saman::Blocking, path: &str, (uid, gid): (u32, u32)) -> R {
    if unsafe { libc::geteuid() } == 0 {
        return std::os::unix::fs::chown(path, Some(uid), Some(gid))
            .map_err(|e| format!("chown {path}: {e}"));
    }
    let sudo = stig::var("SUDO").unwrap_or_else(|| "sudo".into());
    let ok = Command::new(&sudo)
        .args(["-n", "chown", &format!("{uid}:{gid}"), path])
        .status(b)
        .is_ok_and(|s| s.success());
    if ok {
        Ok(())
    } else {
        Err(format!("{sudo} -n chown {uid}:{gid} {path} failed"))
    }
}

fn is_zombie(b: &saman::Blocking, pid: u32) -> bool {
    if let Ok(stat) = eitri::fs::read_sys_to_string(b, "/proc", format!("/proc/{pid}/stat")) {
        return stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'));
    }
    Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output(b)
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim_start()
                .starts_with('Z')
        })
}

/// A process's argv (`environ` false) or the environment it started with, as the system shows them to the same
/// user: `/proc/PID/cmdline` and `/proc/PID/environ` on Linux, `sysctl kern.procargs2` on macOS (no `/proc` there).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn proc_strings(b2: &saman::Blocking, pid: u32, environ: bool) -> R<Vec<String>> {
    let path = format!(
        "/proc/{pid}/{}",
        if environ { "environ" } else { "cmdline" }
    );
    let bytes = eitri::fs::read(b2, &path).map_err(|e| format!("{path}: {e}"))?;
    Ok(bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect())
}

#[cfg(target_os = "macos")]
fn proc_strings(pid: u32, environ: bool) -> R<Vec<String>> {
    let mut argmax: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    let argmax_ptr: *mut libc::c_int = &mut argmax;
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            argmax_ptr.cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(format!(
            "sysctl kern.argmax: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut buf =
        vec![0u8; usize::try_from(argmax).map_err(|_| format!("kern.argmax is {argmax}"))?];
    let mut size = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(format!(
            "sysctl kern.procargs2 of pid {pid}: {}",
            std::io::Error::last_os_error()
        ));
    }
    buf.truncate(size);
    let (argv, env) = split_procargs2(&buf)?;
    Ok(if environ { env } else { argv })
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
fn proc_strings(_pid: u32, _environ: bool) -> R<Vec<String>> {
    Err("reading a process's argv or environment is not implemented on this system".into())
}

/// Is `/proc/PID/environ` refused (EACCES) to a process of the same user without `CAP_SYS_PTRACE`?  That is what a
/// non-dumpable process looks like from outside (`PR_SET_DUMPABLE 0`).  Where the harness has the capability (root on
/// a CI host), which sees through it, `cat` reads under `setpriv` without it, as `run`'s `drop_ptrace` does.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn environ_refused(b: &saman::Blocking, pid: u32) -> R {
    let path = format!("/proc/{pid}/environ");
    let read = if crate::scenario::ptrace_effective(b) {
        let out = Command::new("setpriv")
            .args([
                "--inh-caps=-sys_ptrace",
                "--bounding-set=-sys_ptrace",
                "--",
                "cat",
                &path,
            ])
            .output(b)
            .map_err(|e| format!("cannot run setpriv: {e}"))?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            Ok(())
        } else if stderr.contains("Permission denied") {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        } else {
            Err(std::io::Error::other(stderr.trim().to_string()))
        }
    } else {
        eitri::fs::read(b, &path).map(drop)
    };
    match read {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(()),
        Ok(()) => Err(format!(
            "{path} reads without CAP_SYS_PTRACE: pid {pid} is dumpable"
        )),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// macOS's protection is `PT_DENY_ATTACH`, which only an attach would show (and it signals the attacher): nothing is
/// checked here; a hub that could not deny it refuses keys and says so (`server::harden`).
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn environ_refused(_pid: u32) -> R {
    Ok(())
}

/// `kern.procargs2`'s buffer: argc (a native-endian i32), the executable's path, NUL padding, argc arguments, then the
/// environment up to the first empty string.
#[cfg(any(test, target_os = "macos"))]
fn split_procargs2(buf: &[u8]) -> R<(Vec<String>, Vec<String>)> {
    let head: [u8; 4] = buf
        .get(..4)
        .and_then(|h| h.try_into().ok())
        .ok_or("kern.procargs2 is shorter than its argc")?;
    let argc = usize::try_from(i32::from_ne_bytes(head))
        .map_err(|_| "kern.procargs2 has a negative argc")?;
    let rest = &buf[4..];
    let rest = &rest[rest.iter().position(|&b| b == 0).unwrap_or(rest.len())..];
    let rest = &rest[rest.iter().position(|&b| b != 0).unwrap_or(rest.len())..];
    let mut pieces = rest
        .split(|&b| b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned());
    let argv: Vec<String> = pieces.by_ref().take(argc).collect();
    if argv.len() < argc {
        return Err(format!(
            "kern.procargs2 has {} of its {argc} arguments",
            argv.len()
        ));
    }
    Ok((argv, pieces.take_while(|s| !s.is_empty()).collect()))
}

impl Runner<'_> {
    // ------------------------------------------------------------ names, variables, captures

    fn hub_index(&self, name: Option<&str>) -> R<usize> {
        match name {
            Some(n) => self
                .hubs
                .iter()
                .rposition(|h| h.name == n)
                .ok_or_else(|| format!("no hub named {n:?} was started")),
            None => self
                .hubs
                .len()
                .checked_sub(1)
                .ok_or_else(|| "no hub was started".to_string()),
        }
    }

    fn vars_of(&self, b: &saman::Blocking, hub: Option<usize>) -> BTreeMap<String, String> {
        let from_hub = hub.and_then(|i| self.hubs.get(i)).map(|h| h.vars(b));
        let mut m: BTreeMap<String, String> = from_hub
            .or_else(|| self.active_root.as_deref().map(|r| hub::root_vars(b, r)))
            .map(|v| v.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
            .unwrap_or_default();
        m.insert("HARNESS_PID".into(), std::process::id().to_string());
        m.insert(
            "SCENARIOS".into(),
            self.cfg.scenarios.to_string_lossy().into_owned(),
        );
        // the hub under test (its test-hooks build's `debug-mock` is the mock debug adapter)
        // absolute: a helper started in another directory runs it too
        let hub_bin = eitri::fs::canonicalize(b, &self.cfg.hub_bin)
            .unwrap_or_else(|_| self.cfg.hub_bin.clone());
        m.insert("HUB_BIN".into(), hub_bin.to_string_lossy().into_owned());
        // ratatoskr-mock is built beside domr
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf))
        {
            m.insert(
                "MOCK".into(),
                dir.join("ratatoskr-mock").to_string_lossy().into_owned(),
            );
        }
        m
    }

    fn capture_text(v: &Value) -> String {
        v.as_str().map_or_else(|| v.to_string(), str::to_string)
    }

    /// Replace `$ROOT $HOME $RUN...` and `$PID(hub)` (and, with `captures`, `$NAME`) in a string.  A string that is
    /// just a pid, or just a capture, keeps its JSON type.
    fn subst_str(&self, b: &saman::Blocking, hub: Option<usize>, s: &str, captures: bool) -> Value {
        let vars = self.vars_of(b, hub);
        let pid_of = |name: &str| {
            self.hubs
                .iter()
                .rposition(|h| h.name == name)
                .map(|i| self.hubs[i].pid)
        };
        if s == "$HARNESS_PID" {
            return json!(std::process::id());
        }
        if let Some(name) = s
            .strip_prefix("$PID(")
            .and_then(|r| r.strip_suffix(')'))
            .filter(|n| !n.contains(')'))
            && let Some(p) = pid_of(name)
        {
            return json!(p);
        }
        if captures && let Some(v) = s.strip_prefix('$').and_then(|n| self.caps.0.get(n)) {
            return v.clone();
        }
        let mut out = String::new();
        let mut rest = s;
        while let Some(pos) = rest.find('$') {
            out.push_str(&rest[..pos]);
            rest = &rest[pos..];
            if let Some(r) = rest.strip_prefix("$PID(")
                && let Some((name, after)) = r.split_once(')')
                && let Some(p) = pid_of(name)
            {
                out.push_str(&p.to_string());
                rest = after;
                continue;
            }
            if let Some(name) = VAR_NAMES.iter().find(|n| rest[1..].starts_with(**n))
                && let Some(v) = vars.get(*name)
            {
                out.push_str(v);
                rest = &rest[1 + name.len()..];
                continue;
            }
            if captures {
                let n: String = rest[1..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if let Some(v) = self.caps.0.get(&n) {
                    out.push_str(&Self::capture_text(v));
                    rest = &rest[1 + n.len()..];
                    continue;
                }
            }
            out.push('$');
            rest = &rest[1..];
        }
        out.push_str(rest);
        Value::String(out)
    }

    fn subst(&self, b: &saman::Blocking, hub: Option<usize>, v: &Value, captures: bool) -> Value {
        match v {
            Value::String(s) => self.subst_str(b, hub, s, captures),
            Value::Array(a) => {
                Value::Array(a.iter().map(|x| self.subst(b, hub, x, captures)).collect())
            }
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| (k.clone(), self.subst(b, hub, x, captures)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn text(&self, b: &saman::Blocking, hub: Option<usize>, step: &Step, key: &str) -> R<String> {
        let v = step
            .obj
            .get(key)
            .ok_or_else(|| format!("the step needs \"{key}\""))?;
        match self.subst(b, hub, v, true) {
            Value::String(s) => Ok(s),
            other => Ok(other.to_string()),
        }
    }

    fn strings(
        &self,
        b: &saman::Blocking,
        hub: Option<usize>,
        step: &Step,
        key: &str,
    ) -> R<Vec<String>> {
        let Some(v) = step.obj.get(key) else {
            return Ok(vec![]);
        };
        let a = v
            .as_array()
            .ok_or_else(|| format!("\"{key}\" is an array of strings"))?;
        Ok(a.iter()
            .map(|x| Self::capture_text(&self.subst(b, hub, x, true)))
            .collect())
    }

    fn env_pairs(
        &self,
        b: &saman::Blocking,
        hub: Option<usize>,
        step: &Step,
    ) -> R<Vec<(String, String)>> {
        let Some(v) = step.obj.get("env") else {
            return Ok(vec![]);
        };
        let o = v.as_object().ok_or("\"env\" is an object")?;
        Ok(o.iter()
            .map(|(k, x)| (k.clone(), Self::capture_text(&self.subst(b, hub, x, true))))
            .collect())
    }

    /// The program a `start` or `run` step uses: the one under test, or an absolute path (`$ROOT` is ROOT's: a copy
    /// that `install_bin` made there).
    fn bin(&self, step: &Step, root: &Root) -> R<PathBuf> {
        match str_of(&step.obj, "bin").unwrap_or("under-test") {
            "under-test" => Ok(self.cfg.hub_bin.clone()),
            other => {
                let p = other.replace("$ROOT", &root.path().to_string_lossy());
                if p.starts_with('/') {
                    Ok(PathBuf::from(p))
                } else {
                    Err(format!(
                        "\"bin\" is \"under-test\" or an absolute path, not {other:?}"
                    ))
                }
            }
        }
    }

    /// The root a step without a hub of its own works in: the `root` step's, else the last hub's.
    fn current_root(&self, hub: Option<&str>) -> R<Option<Arc<Root>>> {
        Ok(match hub {
            Some(n) => Some(Arc::clone(&self.hubs[self.hub_index(Some(n))?].root)),
            None => self
                .active_root
                .clone()
                .or_else(|| self.hubs.last().map(|h| Arc::clone(&h.root))),
        })
    }

    /// `$VAR`s and `$ROOT`-style paths of the current root, for the file steps.
    fn path_of(&self, b: &saman::Blocking, step: &Step, key: &str) -> R<PathBuf> {
        let idx = self.hub_index(None).ok();
        Ok(PathBuf::from(self.text(b, idx, step, key)?))
    }

    fn rename(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let (from, to) = (self.path_of(b, step, "from")?, self.path_of(b, step, "to")?);
        eitri::fs::rename(b, &from, &to)
            .map_err(|e| format!("{} -> {}: {e}", from.display(), to.display()))
    }

    fn remove(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let path = self.path_of(b, step, "path")?;
        eitri::fs::remove_file(b, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Copy the hub under test to `to` (mode 0755): a binary that a scenario can replace on disk.
    fn install_bin(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let to = self.path_of(b, step, "to")?;
        if let Some(parent) = to.parent() {
            eitri::fs::create_dir_all(b, parent)
                .map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        // run by the scenario: copied through hlaup, never held open for writing by another thread's fork
        hlaup::copy(b, &self.cfg.hub_bin, &to).map_err(|e| format!("{}: {e}", to.display()))?;
        eitri::fs::set_permissions(b, &to, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        // the copy on the disk in this step: hundreds of MB left to write back made the row's next timed step (a
        // bridge's first fsync behind them) wait seconds under a full run's load
        eitri::fs::open(b, &to)
            .and_then(|f| eitri::sync::file(b, &f))
            .map_err(|e| format!("{}: {e}", to.display()))
    }

    fn pid_arg(&self, step: &Step) -> R<u32> {
        if let Some(h) = str_of(&step.obj, "hub") {
            return Ok(self.hubs[self.hub_index(Some(h))?].pid);
        }
        match step.obj.get("pid") {
            Some(Value::Number(n)) => n
                .as_u64()
                .map(|p| p as u32)
                .ok_or_else(|| "bad pid".to_string()),
            Some(Value::String(name)) => self
                .caps
                .0
                .get(name.trim_start_matches('$'))
                .and_then(Value::as_u64)
                .map(|p| p as u32)
                .ok_or_else(|| format!("no pid captured as {name:?}")),
            _ => self.hub_index(None).map(|i| self.hubs[i].pid),
        }
    }

    fn process_alive(&mut self, b: &saman::Blocking, name: Option<&str>, pid: u32) -> bool {
        if let Some(h) = self.hubs.iter_mut().find(|h| h.pid == pid) {
            return h.exited().is_none();
        }
        if let Some(c) = name.and_then(|n| self.spawned.get_mut(n)) {
            return c.try_wait().ok().flatten().is_none();
        }
        if unsafe { libc::kill(pid as i32, 0) } != 0 || is_zombie(b, pid) {
            return false;
        }
        match name
            .and_then(|n| self.caps.0.get(&format!("{n}_start")))
            .and_then(Value::as_str)
        {
            Some(want) => start_time(b, pid).is_some_and(|t| t == want),
            None => true,
        }
    }

    // ------------------------------------------------------------ steps

    fn step(&mut self, b: &saman::Blocking, step: &Step) -> R {
        if self.hubs.is_empty()
            && self.active_root.is_none()
            && !matches!(step.verb.as_str(), "root" | "start")
            && let Some(var) = root_variable_in(&step.obj)
        {
            return Err(format!(
                "${var} has no value yet: no root exists before a `root` or `start` step, and the step would take the literal text"
            ));
        }
        match step.verb.as_str() {
            "start" => self.start(b, step),
            "root" => {
                self.active_root = Some(Root::new(b)?);
                Ok(())
            }
            "rename" => self.rename(b, step),
            "remove" => self.remove(b, step),
            "install_bin" => self.install_bin(b, step),
            "run" => self.run(b, step),
            "spawn" => self.spawn(b, step),
            "connect" => self.connect(b, step),
            "hello" => self.hello(b, step),
            "chmod" => self.chmod(b, step),
            "send" => self.send(b, step),
            "pause" => {
                self.conn(step)?.pause();
                Ok(())
            }
            "expect" | "expect_next" => self.expect(b, step),
            "poll" => self.poll(b, step),
            "expect_entries" => self.expect_entries(b, step),
            "expect_closed" => {
                let silent = step
                    .obj
                    .get("silent")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.conn(step)?
                    .expect_closed(b, ms(&step.obj, "within_ms", 5000), silent)
            }
            "expect_silent" => self
                .conn(step)?
                .expect_silent(b, ms(&step.obj, "for_ms", 300)),
            "count_events" => self.count_events(b, step),
            "kill" => self.kill(b, step),
            "expect_exit" => self.expect_exit(b, step),
            "file" => self.file(b, step),
            "proc" => self.proc(b, step),
            "write_file" => self.write_file(b, step),
            "runner_listen" => self.runner_listen(b, step),
            "runner_accept" => self.runner_accept(b, step),
            "journal" => self.journal(b, step),
            "sqlite" => self.sqlite(b, step),
            "pid" => self.pid(b, step),
            "class_matrix" => self.class_matrix(b, step),
            "bad_params" => self.bad_params(b, step),
            "measure" => self.measure(b, step),
            "spawn_conn" => self.spawn_conn(b, step),
            "sql_expect" => self.sql_expect(b, step),
            "capture_file" => self.capture_file(b, step),
            "db_digest" => self.db_digest(b, step),
            "http" => self.http(b, step),
            "expect_http" => self.expect_http(b, step),
            "file_grep" => self.file_grep(b, step),
            "control" => self.control(b, step),
            v => Err(format!("verb {v} has no executor")),
        }
    }

    /// `count_events`: the events the connection gets in `for_ms`, counted by name against `at_most` (name → N) and
    /// `none` (names that must not arrive); no line may hold the text `lacks`.
    fn count_events(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let lines = self.conn(step)?.drain_for(b, ms(&step.obj, "for_ms", 1000));
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for l in &lines {
            if let Some(name) = serde_json::from_str::<Value>(l)
                .ok()
                .and_then(|v| v.get("event").and_then(Value::as_str).map(str::to_string))
            {
                *counts.entry(name).or_insert(0) += 1;
            }
        }
        if let Some(most) = step.obj.get("at_most").and_then(Value::as_object) {
            for (name, n) in most {
                let got = counts.get(name).copied().unwrap_or(0);
                if got > n.as_u64().unwrap_or(0) {
                    return Err(format!(
                        "{got} {name} events, at most {n} wanted ({counts:?})"
                    ));
                }
            }
        }
        for name in self.strings(b, None, step, "none")? {
            if let Some(got) = counts.get(&name) {
                let first = lines
                    .iter()
                    .find(|l| l.contains(&format!("\"event\":\"{name}\"")))
                    .map(|l| &l[..l.len().min(300)])
                    .unwrap_or_default();
                return Err(format!(
                    "{got} {name} events arrived, none wanted (the first: {first})"
                ));
            }
        }
        if let Some(text) = str_of(&step.obj, "lacks")
            && let Some(l) = lines.iter().find(|l| l.contains(text))
        {
            return Err(format!("a line holds {text:?}: {}", &l[..l.len().min(200)]));
        }
        Ok(())
    }

    fn conn(&mut self, step: &Step) -> R<&mut Conn> {
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        self.conns
            .get_mut(&name)
            .ok_or_else(|| format!("no connection named {name:?}"))
    }

    fn start(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let name = str_of(&step.obj, "hub").unwrap_or("hub").to_string();
        let same = str_of(&step.obj, "same_root_as")
            .map(|n| self.hub_index(Some(n)))
            .transpose()?;
        let root = match (same, &self.active_root) {
            (Some(i), _) => Arc::clone(&self.hubs[i].root),
            (None, Some(r)) => Arc::clone(r),
            (None, None) => Root::new(b)?,
        };
        let bin = self.bin(step, &root)?;
        // variables that exist before the hub does: the root's own directories
        let r = root.path().to_string_lossy().into_owned();
        let pre: BTreeMap<&str, String> = BTreeMap::from([
            ("ROOT", r.clone()),
            (stig::HOME_VAR, format!("{r}/home")),
            ("RUN", format!("{r}/run")),
            ("DATA", format!("{r}/data")),
            ("CONFIG", format!("{r}/config")),
            ("STATE", format!("{r}/state/drgnx")),
            (
                "SCENARIOS",
                self.cfg.scenarios.to_string_lossy().into_owned(),
            ),
        ]);
        let pre_sub = |s: String| -> String {
            let mut out = s;
            for (k, v) in &pre {
                out = out.replace(&format!("${k}"), v);
            }
            out
        };
        let args: Vec<String> = self
            .strings(b, None, step, "args")?
            .into_iter()
            .map(pre_sub)
            .collect();
        let env: Vec<(String, String)> = self
            .env_pairs(b, None, step)?
            .into_iter()
            .map(|(k, v)| (k, pre_sub(v)))
            .collect();
        self.started += 1;
        let sequenced = args.iter().any(|a| a == "--test-sequencer");
        let mut hub = Hub::start(
            b,
            StartSpec {
                name: &name,
                root,
                bin: &bin,
                args,
                env,
                parent_pid: std::process::id(),
                index: self.started,
            },
        )?;
        let ready = if step
            .obj
            .get("wait")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            hub.wait_ready(b, Duration::from_secs(10))
                .and_then(|()| Self::services_run(b, &hub, sequenced, SERVICE_STEP))
        } else {
            Ok(())
        };
        self.hubs.push(hub);
        ready
    }

    /// Wait until the process of each service of HUB runs: the hub answers before them, and a question to a service is an
    /// error until then. A hub that keeps no service, or has no `services/list`, is ready. A hub with a sequencer
    /// (SEQUENCED) holds the events of the services until a serving step, so it is asked to answer when they run.
    fn services_run(b: &saman::Blocking, hub: &Hub, sequenced: bool, within: Duration) -> R {
        let mut conn = Conn::open(b, &hub.socket, Duration::from_secs(2))?;
        let (user, caps) = (HelloSpec::user(), &mut Captures::default());
        Self::do_hello(b, &mut conn, &hub.cap(), &user, caps, None)?;
        let mut ask = |conn: &mut Conn, method: &str, params: Value| {
            let id = conn.next_id;
            conn.next_id += 1;
            let line = json!({"id": id, "method": method, "params": params});
            conn.send_line(&line.to_string(), true)?;
            conn.expect(b, &json!({"id": id}), within, caps)
        };
        if sequenced {
            return ask(&mut conn, "__test_services_run", json!({}))
                .map(drop)
                .map_err(|e| {
                    let log = hub.log_tail(b);
                    format!("a service does not run: {e}; the hub's log:\n{log}")
                });
        }
        let mut follows = false;
        loop {
            let answer = ask(&mut conn, "services/list", json!({}))?;
            let all = answer["result"]["services"].as_array();
            if all.is_none_or(|all| all.iter().all(|s| s["state"] == "running")) {
                return Ok(());
            }
            if !follows {
                let cursor = answer["result"]["cursor"].clone();
                ask(&mut conn, "bus/subscribe", json!({"cursors": [cursor]}))?;
                follows = true;
            }
            let moved = json!({"event": "bus/change", "data": {"store": "services"}});
            conn.expect(b, &moved, within, &mut Captures::default())
                .map_err(|e| {
                    let log = hub.log_tail(b);
                    format!("a service does not run ({answer}): {e}; the hub's log:\n{log}")
                })?;
        }
    }

    /// What the threads of each service process of H wait on ([`proc_waits`]); its processes are those that
    /// `services/list` names on a connection of its own. The question, its connect too, takes at most half of what is
    /// left of the row's bound, so that the dump and the evidence are still taken.
    fn service_waits(&self, b: &saman::Blocking, h: &Hub) -> String {
        let within = self.failure_wait(FAILURE_SERVICES);
        hub::row_waits_until(stund::real::instant() + within);
        let listed = ask_services(b, h, within);
        hub::row_waits_until(self.bound_end);
        let listed = match listed {
            Ok(listed) => listed,
            Err(e) => return format!("\nhub {}: its services are not known: {e}", h.name),
        };
        let mut out = String::new();
        for s in listed["result"]["services"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let name = s["service"].as_str().unwrap_or("?");
            match s["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()) {
                Some(pid) => out.push_str(&format!(
                    "\nservice {name} of hub {} (pid {pid}), what it waits on:\n{}",
                    h.name,
                    proc_waits(b, pid)
                )),
                None => out.push_str(&format!(
                    "\nservice {name} of hub {}: {}, with no process",
                    h.name, s["state"]
                )),
            }
        }
        out
    }

    /// MOST, or half of what is left of the row's bound when that is less.
    fn failure_wait(&self, most: Duration) -> Duration {
        let left = self
            .bound_end
            .saturating_duration_since(stund::real::instant());
        (left / 2).min(most)
    }

    /// H's dump for a failure ([`Runner::ask_dump`]), waited for at most half of what is left of the row's bound, so that
    /// the evidence is still copied.
    fn failure_dump(&self, b: &saman::Blocking, h: &Hub) -> String {
        let said = self.ask_dump(b, &h.env.vars, &h.root, self.failure_wait(FAILURE_DUMP));
        format!("\nhub {}: {said}", h.name)
    }

    /// The hub of ROOT (found with ENV, as a `run` finds it) asked for its dump (`debug stacks`): the dumps of the hub and
    /// of its jobs service land in their log folders, which the row's evidence keeps. What it said, for the failure, once
    /// both dumps are there; never longer than WITHIN.
    fn ask_dump(
        &self,
        b: &saman::Blocking,
        env: &BTreeMap<String, String>,
        root: &Root,
        within: Duration,
    ) -> String {
        let begun = stund::real::instant();
        let (out, err) = (
            root.path().join("debug-stacks.log"),
            root.path().join("debug-stacks.err"),
        );
        let log = |p: &Path| {
            eitri::open_append(b, p, Some(0o644)).map(|f| Io::file(std::os::fd::OwnedFd::from(f)))
        };
        let text = |p: &Path| eitri::fs::read_to_string(b, p).unwrap_or_default();
        // every ask of this root appends to the two files: what this one says starts where they end now
        let (had_out, had_err) = (text(&out).len(), text(&err).len());
        let (Ok(out_io), Ok(err_io)) = (log(&out), log(&err)) else {
            return "the hub's dump was not asked for (no file for its answer)".into();
        };
        let child = Command::new(&self.cfg.hub_bin)
            .args(["debug", "stacks"])
            .env_clear()
            .envs(env)
            .current_dir(root.path())
            .spawn(b, Io::Null, out_io, err_io);
        let Ok(mut child) = child else {
            return "the hub's dump was not asked for (the command did not start)".into();
        };
        // its end is the event (its pidfd), for at most WITHIN; one that overran is ended
        if !crate::wait::ends(child.id(), Some(within)) {
            annall::done(child.kill(), "end the dump's ask");
        }
        annall::done(child.wait(), "reap the dump's ask");
        let said = |p: &Path, had: usize| text(p).get(had..).unwrap_or_default().to_owned();
        let (out, err) = (said(&out, had_out), said(&err, had_err));
        let left = within.saturating_sub(stund::real::instant().saturating_duration_since(begun));
        let missing = await_service_dump(b, &out, left);
        format!("the hub's dump: {} {}{missing}", out.trim(), err.trim())
    }

    /// Run the program with ARGS in ROOT, COPIES at once, and wait for all (WITHIN): each one's exit code and output.
    fn run_copies(
        &mut self,
        b: &saman::Blocking,
        bin: &Path,
        args: &[String],
        env: &BTreeMap<String, String>,
        root: &Root,
        (copies, within): (u64, Duration),
    ) -> R<Vec<(Option<i32>, String, String)>> {
        let mut children = Vec::new();
        for _ in 0..copies {
            self.started += 1;
            let (out_path, err_path) = (
                root.path().join(format!("run-{}.out", self.started)),
                root.path().join(format!("run-{}.err", self.started)),
            );
            let log = |p: &Path| -> R<Io> {
                eitri::open_append(b, p, Some(0o644))
                    .map(|f| Io::file(std::os::fd::OwnedFd::from(f)))
                    .map_err(|e| format!("{}: {e}", p.display()))
            };
            let child = Command::new(bin)
                .args(args)
                .env_clear()
                .envs(env)
                .current_dir(root.path())
                .spawn(b, Io::Null, log(&out_path)?, log(&err_path)?)
                .map_err(|e| format!("cannot run {}: {e}", bin.display()))?;
            children.push((child, out_path, err_path));
        }
        // the window counts the time these runs ran, not the time a loaded host took to run them: it looks at their
        // processes (a window with no process to look at charges every millisecond: a `git init` that a host of load
        // 59 did not run for 30 s failed a row, gate c26b)
        let mut deadline = hub::Deadline::watching(
            within,
            hub::watched(None, children.iter().map(|(c, _, _)| Some(c.id()))),
        );
        let mut done = Vec::new();
        for (mut child, out_path, err_path) in children {
            let status = loop {
                if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                    break s;
                }
                if deadline.left(b).is_zero() {
                    // where the hub waits while the copy still runs: its dump, kept with the row's evidence
                    let dumped = self.ask_dump(b, env, root, Duration::from_secs(20));
                    // the child is ended; it may have exited in the meantime
                    annall::done(child.kill(), "end a copy that overran");
                    annall::done(child.wait(), "reap a copy that overran");
                    return Err(format!(
                        "{} {} did not end {}; {dumped}",
                        bin.display(),
                        args.join(" "),
                        deadline.ended(within)
                    ));
                }
                // the copy's end is the event (its pidfd); the slice only asks the window's budget again
                crate::wait::ends(child.id(), Some(hub::SLICE));
            };
            done.push((
                status.code(),
                eitri::fs::read_to_string(b, &out_path).unwrap_or_default(),
                eitri::fs::read_to_string(b, &err_path).unwrap_or_default(),
            ));
        }
        Ok(done)
    }

    /// `run`: the program with `args` in the hub's root (else the `root` step's, else a new one), its environment
    /// the root's (and `DRGNX_HUB_PARENT_PID` the harness's, so a hub it starts detached ends with the scenario).
    /// `concurrent` N starts N copies at once; `retry_ms` tries again until `expect_code` and `expect_stdout` hold;
    /// `within_ms` (30 s) is the window of one run, above the command's own deadline. `drop_ptrace` runs it without
    /// `CAP_SYS_PTRACE` when the harness has it (root on a CI host): under `setpriv`
    /// (a row with it is skipped where `setpriv` is missing, `scenario::gate`).
    fn run(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let hub_name = str_of(&step.obj, "hub");
        let idx = match hub_name {
            Some(n) => Some(self.hub_index(Some(n))?),
            None if self.active_root.is_some() => None,
            None => self.hub_index(None).ok(),
        };
        let root = match self.current_root(hub_name)? {
            Some(r) => r,
            None => Root::new(b)?,
        };
        let mut bin = self.bin(step, &root)?;
        let mut args = self.strings(b, idx, step, "args")?;
        if step.obj.get("drop_ptrace").and_then(Value::as_bool) == Some(true)
            && crate::scenario::ptrace_effective(b)
        {
            let mut wrapped: Vec<String> =
                ["--inh-caps=-sys_ptrace", "--bounding-set=-sys_ptrace", "--"]
                    .map(String::from)
                    .into();
            wrapped.push(bin.to_string_lossy().into_owned());
            wrapped.append(&mut args);
            (bin, args) = (PathBuf::from("setpriv"), wrapped);
        }
        let mut extra = vec![(
            "DRGNX_HUB_PARENT_PID".to_string(),
            std::process::id().to_string(),
        )];
        extra.extend(self.env_pairs(b, idx, step)?);
        let env = root.base_env(b, extra);
        let copies = step
            .obj
            .get("concurrent")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        let retry_until = Instant::now() + ms(&step.obj, "retry_ms", 0);
        let within = ms(&step.obj, "within_ms", 30_000);
        // why the try before this one was not good: a try that is cut short does not hide it
        let mut before = String::new();
        loop {
            let outs = self
                .run_copies(b, &bin, &args, &env, &root, (copies, within))
                .map_err(|e| format!("{e}{before}"))?;
            match self.check_run(b, idx, step, &outs) {
                Ok(()) => return Ok(()),
                Err(e) if Instant::now() < retry_until && !hub::row_is_over() => {
                    before = format!("; the try before it: {e}");
                    // timer: user-schedule — the scenario's own `retry_ms`: it asks for the run to be tried again
                    stund::sleep_blocking(Duration::from_millis(100))
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// The `run` step's captures and expectations against the outputs of its copies (each one must hold).
    fn check_run(
        &mut self,
        b: &saman::Blocking,
        idx: Option<usize>,
        step: &Step,
        outs: &[(Option<i32>, String, String)],
    ) -> R {
        for (code, stdout, stderr) in outs {
            if let Some(name) = str_of(&step.obj, "capture") {
                self.caps.0.insert(name.to_string(), json!({"stdout": stdout, "code": code, "json": serde_json::from_str::<Value>(stdout).ok()}));
            }
            if let Some(want) = step.obj.get("expect_code").and_then(Value::as_i64)
                && *code != Some(want as i32)
            {
                return Err(format!(
                    "exit code {code:?}, wanted {want}; stdout: {} stderr: {}",
                    stdout.trim(),
                    stderr.trim()
                ));
            }
            if let Some(want) = str_of(&step.obj, "expect_stderr")
                && !stderr.contains(want)
            {
                return Err(format!(
                    "stderr lacks {want:?}: {}; exit code {code:?}",
                    stderr.trim()
                ));
            }
            if let Some(want) = step.obj.get("expect_stdout") {
                let want = self.subst(b, idx, want, true);
                match &want {
                    Value::String(s) if !stdout.contains(s.as_str()) => {
                        return Err(format!("stdout lacks {s:?}: {}", stdout.trim()));
                    }
                    Value::String(_) => {}
                    pattern => {
                        let got: Value = serde_json::from_str(stdout)
                            .map_err(|_| format!("stdout is not JSON: {}", stdout.trim()))?;
                        matcher::matches(pattern, &got, &mut self.caps)
                            .map_err(|e| format!("stdout: {e}"))?;
                    }
                }
            }
        }
        Ok(())
    }

    fn spawn(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let argv = self.strings(b, None, step, "argv")?;
        let (prog, rest) = argv.split_first().ok_or("\"argv\" needs a program")?;
        // capture_stdout {regex, name}: the first stdout line that matches, within 5 s, becomes the capture `name`
        let grab = match step.obj.get("capture_stdout") {
            Some(Value::Object(c)) => Some((
                str_of(c, "regex")
                    .ok_or("capture_stdout needs \"regex\"")?
                    .to_string(),
                str_of(c, "name")
                    .ok_or("capture_stdout needs \"name\"")?
                    .to_string(),
            )),
            Some(_) => return Err("\"capture_stdout\" is {regex, name}".into()),
            None => None,
        };
        let stdout = if grab.is_some() { Io::Pipe } else { Io::Null };
        let name = str_of(&step.obj, "capture")
            .ok_or("\"capture\" names the pid")?
            .to_string();
        // its stderr goes to `spawn-NAME.err` in the current root, where a failed row's evidence takes it from
        let stderr = match self.current_root(None)? {
            Some(root) => {
                let err = root.path().join(format!("spawn-{name}.err"));
                let file = eitri::open_append(b, &err, Some(0o644))
                    .map_err(|e| format!("{}: {e}", err.display()))?;
                Io::file(std::os::fd::OwnedFd::from(file))
            }
            None => Io::Null,
        };
        let mut child = Command::new(prog)
            .args(rest)
            .spawn(b, Io::Null, stdout, stderr)
            .map_err(|e| format!("cannot start {prog}: {e}"))?;
        if let (Some((regex, cap)), Some(out)) = (grab, child.stdout.take()) {
            match crate::http::wait_capture(b, out, &regex, Duration::from_secs(5)) {
                Ok(v) => {
                    let value = v.parse::<u64>().map_or(Value::String(v), |n| json!(n));
                    self.caps.0.insert(cap, value);
                }
                Err(e) => {
                    // the helper is ended; it may have exited in the meantime
                    annall::done(child.kill(), "end a helper whose capture failed");
                    annall::done(child.wait(), "reap a helper whose capture failed");
                    return Err(e);
                }
            }
        }
        self.caps.0.insert(name.clone(), json!(child.id()));
        if let Some(t) = start_time(b, child.id()) {
            self.caps.0.insert(format!("{name}_start"), json!(t));
        }
        self.spawned.insert(name, child);
        Ok(())
    }

    fn connect(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(str_of(&step.obj, "hub"))?;
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let hub = &self.hubs[idx];
        let socket = Self::capture_text(&self.subst(
            b,
            Some(idx),
            &json!(str_of(&step.obj, "socket").unwrap_or("main")),
            true,
        ));
        let path = match socket.as_str() {
            "main" => hub.socket.clone(),
            s if s.starts_with("path:") => PathBuf::from(&s[5..]),
            s if s.starts_with("agent:") => agent_socket(hub, &s[6..])?,
            other => {
                return Err(format!(
                    "\"socket\" is \"main\", \"agent:SID\" or \"path:STRING\", not {other:?}"
                ));
            }
        };
        let who = str_of(&step.obj, "as").unwrap_or("user");
        let mut conn = match who {
            "user" | "service" | "raw" => Conn::open(b, &path, Duration::from_secs(2))?,
            "other-uid" => {
                if !crate::scenario::sudo_available(b) {
                    return Err("\"other-uid\" needs root or passwordless sudo".into());
                }
                Conn::open_as_other_uid(b, &path, hub.root.path())?
            }
            other => {
                return Err(format!(
                    "\"as\" is user, service, raw or other-uid, not {other:?}"
                ));
            }
        };
        conn.hub_pid = Some(hub.pid);
        self.conns.insert(name.clone(), conn);
        if who == "user" {
            let cap = self.hubs[idx].cap();
            let conn = self.conns.get_mut(&name).expect("just inserted");
            Self::do_hello(b, conn, &cap, &HelloSpec::user(), &mut self.caps, None)?;
        }
        Ok(())
    }

    fn hello(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(str_of(&step.obj, "hub")).ok();
        let proof = match str_of(&step.obj, "proof").unwrap_or("valid") {
            "valid" => Proof::Valid,
            "wrong" => Proof::Wrong,
            "none" => Proof::None,
            r if r.starts_with("replay:") => Proof::Replay(r[7..].to_string()),
            other => {
                return Err(format!(
                    "\"proof\" is valid, wrong, none or replay:NAME, not {other:?}"
                ));
            }
        };
        let spec = HelloSpec {
            proof,
            proto: step.obj.get("proto").and_then(Value::as_u64).unwrap_or(1),
            class: str_of(&step.obj, "expect_class").map(str::to_string),
            error: str_of(&step.obj, "expect_error").map(str::to_string),
            result: step
                .obj
                .get("expect_result")
                .map(|p| self.subst(b, idx, p, false)),
        };
        let cap = idx.map(|i| self.hubs[i].cap()).unwrap_or_default();
        let capture = str_of(&step.obj, "capture").map(str::to_string);
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let conn = self
            .conns
            .get_mut(&name)
            .ok_or_else(|| format!("no connection named {name:?}"))?;
        Self::do_hello(b, conn, &cap, &spec, &mut self.caps, capture.as_deref())
    }

    /// The v1 hello macro: read the challenge, send `hello` with the proof, check the class and (for a valid proof) the hub's proof.
    fn do_hello(
        b: &saman::Blocking,
        conn: &mut Conn,
        cap_file: &Path,
        spec: &HelloSpec,
        caps: &mut Captures,
        capture: Option<&str>,
    ) -> R {
        let hub_nonce = conn.challenge(b, Duration::from_secs(5))?;
        let client_nonce = random_hex(16);
        let cap = eitri::fs::read_to_string(b, cap_file)
            .map(|t| t.trim().to_string())
            .unwrap_or_default();
        let id = conn.next_id;
        conn.next_id += 1;
        let line = if let Proof::Replay(name) = &spec.proof {
            Self::capture_text(
                caps.0
                    .get(name)
                    .ok_or_else(|| format!("no line captured as {name:?}"))?,
            )
        } else {
            let mut params =
                json!({"proto": spec.proto, "nonce": client_nonce, "client": "conformance"});
            match &spec.proof {
                Proof::Valid => {
                    params["proof"] = json!(client_proof(&cap, &hub_nonce, &client_nonce))
                }
                Proof::Wrong => params["proof"] = json!("0".repeat(64)),
                _ => {}
            }
            json!({"id": id, "method": "hello", "params": params}).to_string()
        };
        if let Some(name) = capture {
            caps.0.insert(name.to_string(), Value::String(line.clone()));
        }
        conn.send_line(&line, true)?;
        let reply_id = serde_json::from_str::<Value>(&line)
            .ok()
            .map_or(json!(id), |v| v["id"].clone());
        let reply = conn.expect(
            b,
            &json!({"id": reply_id}),
            Duration::from_secs(5),
            &mut Captures::default(),
        )?;
        if let Some(err) = reply.get("error") {
            return match &spec.error {
                Some(code) if err["code"] == json!(code) => Ok(()),
                Some(code) => Err(format!("hello was refused with {err}, wanted code {code}")),
                None => Err(format!("hello was refused: {err}")),
            };
        }
        if let Some(code) = &spec.error {
            return Err(format!(
                "hello was answered, wanted the error {code}: {reply}"
            ));
        }
        let result = &reply["result"];
        if let Some(class) = &spec.class
            && result["class"] != json!(class)
        {
            return Err(format!(
                "hello made the connection {}, wanted {class:?}",
                result["class"]
            ));
        }
        if matches!(spec.proof, Proof::Valid) {
            let want = hub_proof(&cap, &client_nonce, &hub_nonce);
            if result["proof"] != json!(want) {
                return Err(format!(
                    "the hub's proof is {}, wanted {want}",
                    result["proof"]
                ));
            }
        }
        if let Some(pattern) = &spec.result {
            matcher::matches(pattern, result, caps).map_err(|e| format!("hello's result: {e}"))?;
        }
        Ok(())
    }

    /// `chmod`: `mode` (octal) and/or `owner`: `"other"` gives PATH to uid and gid 65534, `"self"` back to this
    /// process's (root does it itself; anyone else through passwordless `$SUDO chown`, so the row needs `sudo`).
    fn chmod(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(str_of(&step.obj, "hub")).ok();
        let path = self.text(b, idx, step, "path")?;
        let owner = str_of(&step.obj, "owner");
        let ids = match owner {
            None => None,
            Some("other") => Some((65534, 65534)),
            Some("self") => Some(unsafe { (libc::geteuid(), libc::getegid()) }),
            Some(o) => return Err(format!("\"owner\" is other or self, not {o:?}")),
        };
        // back to this user first (its mode can then be set), to another one last
        if owner == Some("self")
            && let Some(ids) = ids
        {
            chown(b, &path, ids)?;
        }
        if let Some(mode) = str_of(&step.obj, "mode") {
            let bits = u32::from_str_radix(mode, 8).map_err(|_| format!("bad mode {mode:?}"))?;
            eitri::fs::set_permissions(b, &path, std::fs::Permissions::from_mode(bits))
                .map_err(|e| format!("chmod {path}: {e}"))?;
        } else if owner.is_none() {
            return Err("chmod needs \"mode\" (an octal string) or \"owner\"".into());
        }
        if owner == Some("other")
            && let Some(ids) = ids
        {
            chown(b, &path, ids)?;
        }
        Ok(())
    }

    fn send(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let (data, newline): (Vec<u8>, bool) = if let Some(j) = step.obj.get("json") {
            (
                repeat(&self.subst(b, idx, j, true))?
                    .to_string()
                    .into_bytes(),
                true,
            )
        } else if step.obj.contains_key("raw") {
            let nl = !step
                .obj
                .get("no_newline")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            (self.text(b, idx, step, "raw")?.into_bytes(), nl)
        } else if let Some(bytes) = step.obj.get("bytes").and_then(Value::as_object) {
            let fill = str_of(bytes, "fill").unwrap_or("a");
            let n = bytes
                .get("n")
                .and_then(Value::as_u64)
                .ok_or("bytes needs \"n\"")? as usize;
            (
                fill.repeat(n).into_bytes(),
                bytes
                    .get("newline")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            )
        } else {
            return Err("send needs one of json, raw, bytes".into());
        };
        let mut data = data;
        if newline {
            data.push(b'\n');
        }
        let eof = step
            .obj
            .get("eof")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // `"confirm": true` on a `config/settings` send: the user allows what the hub holds for them at once
        let confirm = step
            .obj
            .get("confirm")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            .then(|| {
                let j = step.obj.get("json")?;
                let id = j.get("id").and_then(Value::as_i64)?;
                let n = j.pointer("/params/overrides").and_then(Value::as_array);
                Some((id, n.map_or(0, |a| a.len() as i64)))
            })
            .flatten();
        let within = ms(&step.obj, "within_ms", 5000);
        let conn = self.conn(step)?;
        conn.send_bytes(&data)?;
        if let Some((id, requested)) = confirm {
            conn.settle_pending(b, id, requested, within)?;
        }
        if eof {
            conn.close_write()?;
        }
        Ok(())
    }

    fn expect(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let pattern = self.subst(
            b,
            idx,
            step.obj.get("json").ok_or("expect needs \"json\"")?,
            false,
        );
        let past = step.obj.get("past").map(|p| self.subst(b, idx, p, false));
        let within = ms(&step.obj, "within_ms", 5000);
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let conn = self
            .conns
            .get_mut(&name)
            .ok_or_else(|| format!("no connection named {name:?}"))?;
        if step.verb == "expect" {
            conn.expect(b, &pattern, within, &mut self.caps)
        } else {
            conn.expect_next(b, &pattern, past.as_ref(), within, &mut self.caps)
        }
        .map(|_| ())
    }

    /// `poll`: send the request `json` on `conn` and take its reply (by id) until one matches `expect`, every
    /// `every_ms` within `within_ms`: state the hub reaches in the background (sessions resumed after a restart),
    /// read back rather than waited for as an event that may have gone before the row subscribed.  `advance_ms`: the hub
    /// runs on its test clock, and between tries the clock moves that much too (`__test_advance`, its answer awaited).
    fn poll(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let request = self.subst(
            b,
            idx,
            step.obj.get("json").ok_or("poll needs \"json\"")?,
            true,
        );
        let id = request
            .get("id")
            .cloned()
            .ok_or("poll's request needs an \"id\"")?;
        let pattern = self.subst(
            b,
            idx,
            step.obj.get("expect").ok_or("poll needs \"expect\"")?,
            false,
        );
        let (within, every) = (
            ms(&step.obj, "within_ms", 5000),
            ms(&step.obj, "every_ms", 200),
        );
        let line = format!("{request}\n");
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let mut deadline = self.window(within, idx);
        let conn = self
            .conns
            .get_mut(&name)
            .ok_or_else(|| format!("no connection named {name:?}"))?;
        // the last reply that did not match: a wait for the next one that is cut short does not hide it
        let mut before = String::new();
        loop {
            conn.send_bytes(line.as_bytes())?;
            let left = deadline.left(b);
            // the reply is taken off the connection whether it matches or not, so none piles up for later steps
            let reply = conn
                .expect(b, &json!({ "id": id }), left, &mut Captures::default())
                .map_err(|e| format!("{e}{before}"))?;
            let mut trial = self.caps.clone();
            match matcher::matches(&pattern, &reply, &mut trial) {
                Ok(()) => {
                    self.caps = trial;
                    return Ok(());
                }
                Err(e) if deadline.left(b) <= every => {
                    return Err(format!(
                        "no reply matched {pattern} {} ({e}); the last: {reply}",
                        deadline.ended(within)
                    ));
                }
                Err(e) => {
                    before = format!("; the reply before it did not match ({e}): {reply}");
                    if let Some(ms) = step.obj.get("advance_ms").and_then(Value::as_u64) {
                        conn.advance(b, ms, deadline.left(b))?;
                    }
                    // timer: user-schedule — the poll step's own `every_ms`: the scenario asks for the request again
                    stund::sleep_blocking(every)
                }
            }
        }
    }

    /// Every method of the registry with required params gets `{}` and a wrong type for its first required key, on
    /// `conn`.  The registry is the one the code holds (`runstav::registry::methods_json`, what `ratatoskr methods
    /// --json` prints); a step that names `registry` reads that file instead (a relative path is from the current
    /// directory), as a test of the runner itself does.  Each must be refused
    /// `invalid-params` with a `path`: for `{}` one of the required keys, for the wrong type that key or a place in it
    /// (`source.kind`: a value with a tag reads `[]` as one with no tag).  `hello`, which
    /// a connection says once, and a method whose classes leave out `user`, go on a fresh connection (no hello: the
    /// service class) each time.
    fn bad_params(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let (file, reg): (String, Value) = if step.obj.contains_key("registry") {
            let file = self.text(b, None, step, "registry")?;
            let text = eitri::fs::read_to_string(b, &file).map_err(|e| format!("{file}: {e}"))?;
            let reg = serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))?;
            (file, reg)
        } else {
            (
                "the registry in code".to_string(),
                runstav::registry::methods_json(),
            )
        };
        let methods = reg
            .get("methods")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{file} has no \"methods\""))?;
        let conn_name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let socket = self.hubs[self.hub_index(str_of(&step.obj, "hub"))?]
            .socket
            .clone();
        let within = ms(&step.obj, "within_ms", 5000);
        let (mut id, mut probed, mut failed) = (1_000_000u64, 0, Vec::new());
        for m in methods {
            let name = m["name"].as_str().unwrap_or_default();
            let params = &m["params"];
            let required: Vec<&str> = params["required"]
                .as_array()
                .map(|r| r.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let Some(first) = required.first().copied() else {
                continue;
            };
            probed += 1;
            let wrong = if accepts_array(params, &params["properties"][first]) {
                json!(true)
            } else {
                json!([])
            };
            let mut one = Map::new();
            one.insert(first.to_string(), wrong);
            for (p, want) in [
                (json!({}), required.clone()),
                (Value::Object(one), vec![first]),
            ] {
                id += 1;
                let line = json!({"id": id, "method": name, "params": p}).to_string();
                let pattern = json!({ "id": id });
                // a method no user may call (`mcp/attach`: service only) is asked on a connection with no hello too
                let user = m["classes"]
                    .as_array()
                    .is_none_or(|c| c.iter().any(|x| x == "user"));
                let answer = if name == "hello" || !user {
                    let mut fresh = Conn::open(b, &socket, Duration::from_secs(2))?;
                    fresh.send_line(&line, true)?;
                    fresh.expect(b, &pattern, within, &mut self.caps)
                } else {
                    let conn = self
                        .conns
                        .get_mut(&conn_name)
                        .ok_or_else(|| format!("no connection named {conn_name:?}"))?;
                    conn.send_line(&line, true)?;
                    conn.expect(b, &pattern, within, &mut self.caps)
                };
                match answer {
                    Err(e) => failed.push(format!("{name} {p}: {e}")),
                    Ok(a) => {
                        let code = a["error"]["code"].as_str();
                        let path = a["error"]["path"].as_str();
                        let there = |x: &str| {
                            want.iter().any(|w| {
                                x.strip_prefix(w)
                                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
                            })
                        };
                        if code != Some("invalid-params") || !path.is_some_and(there) {
                            failed.push(format!(
                                "{name} {p}: wanted invalid-params at one of {want:?}, got {a}"
                            ));
                        }
                    }
                }
            }
        }
        if probed == 0 {
            return Err(format!("{file}: no method has required params"));
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(failed.join("; "))
        }
    }

    /// Every method of `table` (`{method: [classes]}`; a relative path is from the current directory) called with
    /// `{}` from each class: `user` (a valid hello on the main socket), `service` (no hello) and, with `agent` (a SID
    /// the hub serves through `args`, e.g. `--agent-socket SID:JOB`), `agent` (that session's socket).  A class the
    /// table lists must not get `not-allowed`; any other must.  The hubs are the step's own (started with `args` and
    /// `env`): one for the table, and for each method of `last` (default `restart`, `shutdown`: a user call runs them)
    /// a fresh one per class, so the matrix never ends a hub it still tests.
    fn class_matrix(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let file = self.text(b, None, step, "table")?;
        let text = eitri::fs::read_to_string(b, &file).map_err(|e| format!("{file}: {e}"))?;
        let table: BTreeMap<String, Vec<String>> =
            serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))?;
        let agent = str_of(&step.obj, "agent").map(str::to_string);
        let last: Vec<String> = match step.obj.get("last") {
            Some(_) => self.strings(b, None, step, "last")?,
            None => vec!["restart".into(), "shutdown".into()],
        };
        let within = ms(&step.obj, "within_ms", 5000);
        let mut classes = vec!["user", "service"];
        if agent.is_some() {
            classes.push("agent");
        }
        let mut hub_step = Map::new();
        for k in ["args", "env"] {
            if let Some(v) = step.obj.get(k) {
                hub_step.insert(k.into(), v.clone());
            }
        }
        let (mut id, mut calls, mut failed) = (2_000_000u64, 0, Vec::new());
        let mut call =
            |r: &mut Self, conns: &mut BTreeMap<&str, Conn>, method: &str, class: &str| {
                id += 1;
                calls += 1;
                let allowed = table[method].iter().any(|c| c == class);
                let conn = conns.get_mut(class).expect("a connection per class");
                let line = json!({"id": id, "method": method, "params": {}}).to_string();
                let answer = conn
                    .send_line(&line, true)
                    .and_then(|()| conn.expect(b, &json!({ "id": id }), within, &mut r.caps));
                let refused = |a: &Value| a["error"]["code"] == "not-allowed";
                match answer {
                    Err(e) => failed.push(format!("{method} as {class}: {e}")),
                    Ok(a) if allowed && refused(&a) => {
                        failed.push(format!("{method} as {class}: allowed, but refused: {a}"))
                    }
                    Ok(a) if !allowed && !refused(&a) => {
                        failed.push(format!("{method} as {class}: not allowed, but got {a}"))
                    }
                    Ok(_) => {}
                }
            };
        let main = self.matrix_hub(b, &hub_step)?;
        let mut conns = self.matrix_conns(b, main, &classes, agent.as_deref())?;
        for method in table.keys().filter(|m| !last.contains(m)) {
            for &class in &classes {
                call(self, &mut conns, method.as_str(), class);
            }
        }
        drop(conns);
        self.hubs[main].terminate();
        for method in last.iter().filter(|m| table.contains_key(*m)) {
            for &class in &classes {
                let fresh = self.matrix_hub(b, &hub_step)?;
                let mut conns = self.matrix_conns(b, fresh, &[class], agent.as_deref())?;
                call(self, &mut conns, method.as_str(), class);
                drop(conns);
                self.hubs[fresh].terminate();
            }
        }
        if calls == 0 {
            return Err(format!("{file}: no method"));
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(failed.join("; "))
        }
    }

    /// A hub of the class matrix's own (its step's `args` and `env`): its index.
    fn matrix_hub(&mut self, b: &saman::Blocking, obj: &Map<String, Value>) -> R<usize> {
        let mut obj = obj.clone();
        obj.insert("hub".into(), json!(format!("matrix-{}", self.started + 1)));
        self.start(
            b,
            &Step {
                line: 0,
                verb: "start".into(),
                obj,
            },
        )?;
        self.hub_index(None)
    }

    /// One connection per class to hub HUB: `user` said a valid hello, `service` nothing, `agent` is AGENT's socket.
    fn matrix_conns<'c>(
        &mut self,
        b: &saman::Blocking,
        hub: usize,
        classes: &[&'c str],
        agent: Option<&str>,
    ) -> R<BTreeMap<&'c str, Conn>> {
        let mut conns = BTreeMap::new();
        for &class in classes {
            let h = &self.hubs[hub];
            let conn = match class {
                "user" => {
                    let mut c = Conn::open(b, &h.socket, Duration::from_secs(2))?;
                    Self::do_hello(
                        b,
                        &mut c,
                        &h.cap(),
                        &HelloSpec::user(),
                        &mut self.caps,
                        None,
                    )?;
                    c
                }
                "agent" => Conn::open(
                    b,
                    &agent_socket(h, agent.unwrap_or_default())?,
                    Duration::from_secs(2),
                )?,
                _ => Conn::open(b, &h.socket, Duration::from_secs(2))?,
            };
            conns.insert(class, conn);
        }
        Ok(conns)
    }

    fn kill(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let pid = self.pid_arg(step)?;
        let sig = signal_number(str_of(&step.obj, "signal").unwrap_or("TERM"))?;
        if unsafe { libc::kill(pid as i32, sig) } != 0 {
            return Err(format!(
                "kill({pid}, {sig}) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        // a KILLed hub cannot answer or delay: the step ends once it has exited. kill(2) returns before the kernel has
        // ended every thread, and the hub's lock goes with the last one, so a start right after raced it ("another hub
        // serves here"). A TERM is a request the row waits on itself (`expect_exit`).
        if sig == libc::SIGKILL
            && let Some(i) = self.hubs.iter().position(|h| h.pid == pid)
        {
            let within = Duration::from_secs(10);
            let mut deadline = hub::Deadline::new(within, Some(pid));
            while self.hubs[i].exited().is_none() {
                if deadline.left(b).is_zero() {
                    return Err(format!(
                        "the hub {pid} is still running {} ms after a KILL",
                        within.as_millis()
                    ));
                }
                // the hub's end is the event (its pidfd); the slice only asks the window's budget again
                crate::wait::ends(pid, Some(hub::SLICE));
            }
        }
        Ok(())
    }

    fn expect_exit(&mut self, b: &saman::Blocking, step: &Step) -> R {
        use std::os::unix::process::ExitStatusExt;
        let within = ms(&step.obj, "within_ms", 10000);
        let status = if let Some(c) = str_of(&step.obj, "conn") {
            self.conns
                .get_mut(c)
                .ok_or_else(|| format!("no connection named {c:?}"))?
                .wait_exit(b, within)?
        } else if let Some(h) = str_of(&step.obj, "hub") {
            let i = self.hub_index(Some(h))?;
            // the time the hub is blocked on the disk is not charged ([`hub::Deadline`])
            let mut hub_deadline = hub::Deadline::new(within, Some(self.hubs[i].pid));
            loop {
                if let Some(s) = self.hubs[i].exited() {
                    break s;
                }
                if hub_deadline.left(b).is_zero() {
                    return Err(format!(
                        "the hub is still running after {} ms; its log:\n{}",
                        within.as_millis(),
                        self.hubs[i].jsonl_tail(b)
                    ));
                }
                // the hub's end is the event (its pidfd); the slice only asks the window's budget again
                crate::wait::ends(self.hubs[i].pid, Some(hub::SLICE));
            }
        } else {
            let name = str_of(&step.obj, "pid")
                .map(|n| n.trim_start_matches('$').to_string())
                .ok_or("expect_exit needs \"hub\" or \"pid\"")?;
            let child = self.spawned.get_mut(&name).ok_or_else(|| {
                format!(
                    "{name:?} is not a process this scenario spawned (only those can be waited for)"
                )
            })?;
            // the child's own time, as a hub's window is ([`hub::Deadline`])
            let mut deadline = hub::Deadline::new(within, Some(child.id()));
            loop {
                if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                    break s;
                }
                if deadline.left(b).is_zero() {
                    return Err(format!(
                        "{name} is still running {}",
                        deadline.ended(within).replace("within", "after")
                    ));
                }
                // the process's end is the event (its pidfd); the slice only asks the window's budget again
                crate::wait::ends(child.id(), Some(hub::SLICE));
            }
        };
        if let Some(want) = step.obj.get("code").and_then(Value::as_i64)
            && status.code() != Some(want as i32)
        {
            return Err(format!(
                "ended with {}, wanted exit code {want}",
                hub::describe(status)
            ));
        }
        if let Some(sig) = str_of(&step.obj, "signal")
            && status.signal() != Some(signal_number(sig)?)
        {
            return Err(format!(
                "ended with {}, wanted signal {sig}",
                hub::describe(status)
            ));
        }
        Ok(())
    }

    fn file(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let pattern = self.text(b, idx, step, "path")?;
        let want = step
            .obj
            .get("exists")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if want && step.obj.contains_key("contains") {
            let text = self.text(b, idx, step, "contains")?;
            let mut deadline = self.window(ms(&step.obj, "within_ms", 5000), idx);
            // "count" N: at least N times
            let need = step.obj.get("count").and_then(Value::as_u64).unwrap_or(1) as usize;
            // a log is written a moment later: wait for its folder to say so (the watch is made before each look)
            loop {
                let folder = watch_near(b, Path::new(&pattern))?;
                if eitri::fs::read_to_string(b, glob_file(b, &pattern))
                    .is_ok_and(|t| t.matches(text.as_str()).count() >= need)
                {
                    break;
                }
                let left = deadline.left(b);
                if left.is_zero() {
                    return Err(format!("{pattern} does not contain {text:?}"));
                }
                folder.word(b, Some(left.min(hub::SLICE)));
            }
            // "at_most" N: and no more than N times (a line logged once)
            if let Some(most) = step.obj.get("at_most").and_then(Value::as_u64) {
                let n = eitri::fs::read_to_string(b, glob_file(b, &pattern))
                    .map_or(0, |t| t.matches(text.as_str()).count());
                if n > most as usize {
                    return Err(format!(
                        "{pattern} contains {text:?} {n} times, at most {most} wanted"
                    ));
                }
            }
        }
        let path = glob_file(b, &pattern);
        let meta = eitri::fs::metadata(b, &path);
        if !want {
            return if meta.is_err() {
                Ok(())
            } else {
                // what it holds says why it is there (a file of misses, say)
                let held = eitri::fs::read_to_string(b, &path).unwrap_or_default();
                let held: String = held.chars().take(600).collect();
                Err(format!("{path} exists, holding {held:?}"))
            };
        }
        let meta = meta.map_err(|e| format!("{path}: {e}"))?;
        if step.obj.contains_key("lacks") {
            let text = self.text(b, idx, step, "lacks")?;
            if eitri::fs::read_to_string(b, &path).is_ok_and(|t| t.contains(&text)) {
                return Err(format!("{path} contains {text:?}"));
            }
        }
        if let Some(mode) = str_of(&step.obj, "mode") {
            let bits = u32::from_str_radix(mode, 8).map_err(|_| format!("bad mode {mode:?}"))?;
            if meta.permissions().mode() & 0o7777 != bits {
                return Err(format!(
                    "{path} has mode {:o}, wanted {bits:o}",
                    meta.permissions().mode() & 0o7777
                ));
            }
        }
        if let Some(owner) = step.obj.get("owner") {
            let me = unsafe { libc::geteuid() };
            let ok = match owner {
                Value::String(s) if s == "user" => meta.uid() == me,
                Value::Number(n) => n.as_u64() == Some(u64::from(meta.uid())),
                _ => return Err("\"owner\" is \"user\" or a uid".into()),
            };
            if !ok {
                return Err(format!(
                    "{path} belongs to uid {}, wanted {owner}",
                    meta.uid()
                ));
            }
        }
        if let Some(pattern) = step.obj.get("json") {
            let pattern = self.subst(b, idx, pattern, false);
            let text = eitri::fs::read_to_string(b, &path).map_err(|e| format!("{path}: {e}"))?;
            let got: Value =
                serde_json::from_str(&text).map_err(|e| format!("{path} is not JSON: {e}"))?;
            matcher::matches(&pattern, &got, &mut self.caps).map_err(|e| format!("{path}: {e}"))?;
        }
        Ok(())
    }

    /// A process's argv or the environment it started with (`proc_strings`): `contains` / `lacks` a string, where
    /// `except_var` NAME exempts the entry `NAME=…` from `lacks`.  `launch_env` is the environment this harness gave
    /// the hub with that pid at exec (`Hub::start`: exactly those variables, nothing inherited).  `refused` (with
    /// `environ`): the read is refused to a process of the same user without `CAP_SYS_PTRACE` (`environ_refused`).
    fn proc(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let pid_text = self.text(b, idx, step, "pid")?;
        let pid: u32 = pid_text
            .parse()
            .map_err(|_| format!("\"pid\" is not a pid: {pid_text:?}"))?;
        let part = str_of(&step.obj, "part");
        if step.obj.get("refused").and_then(Value::as_bool) == Some(true) {
            if part != Some("environ") {
                return Err("\"refused\" goes with \"part\": \"environ\"".into());
            }
            return environ_refused(b, pid);
        }
        let (part, strings) = match part {
            Some("argv") => ("argv", proc_strings(b, pid, false)?),
            Some("environ") => ("environ", proc_strings(b, pid, true)?),
            Some("launch_env") => (
                "launch_env",
                self.hubs
                    .iter()
                    .rfind(|h| h.pid == pid)
                    .ok_or_else(|| format!("pid {pid} is not a hub this row started"))?
                    .env
                    .vars
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect(),
            ),
            _ => return Err("\"part\" is \"argv\", \"environ\" or \"launch_env\"".into()),
        };
        // nothing read would pass any `lacks`
        if strings.is_empty() {
            return Err(format!("pid {pid} shows an empty {part}"));
        }
        if step.obj.contains_key("contains") {
            let text = self.text(b, idx, step, "contains")?;
            if !strings.iter().any(|s| s.contains(&text)) {
                return Err(format!("the {part} of pid {pid} does not contain {text:?}"));
            }
        }
        if step.obj.contains_key("lacks") {
            let text = self.text(b, idx, step, "lacks")?;
            let own = str_of(&step.obj, "except_var").map(|n| format!("{n}="));
            if strings
                .iter()
                .any(|s| s.contains(&text) && !own.as_ref().is_some_and(|o| s.starts_with(o)))
            {
                return Err(format!("the {part} of pid {pid} contains {text:?}"));
            }
        }
        Ok(())
    }

    /// `runner_listen`: a runner the hub will link, played by this row (a test-hooks hub with `DRGNX_TEST_RUNNER_LINK`
    /// set to `$ROOT/link`). Its socket `$ROOT/link/<runner>.sock` is bound now and its `record` (a registry record,
    /// JSON) is written beside it: the hub seeds it at its start and dials the socket. Before the hub's `start`.
    fn runner_listen(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let name = str_of(&step.obj, "runner")
            .ok_or("runner_listen needs \"runner\"")?
            .to_string();
        let root = self
            .current_root(None)?
            .ok_or("runner_listen needs a `root` step first")?;
        let dir = root.path().join("link");
        eitri::fs::create_dir_all(b, &dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let socket = dir.join(format!("{name}.sock"));
        let listener = eitri::socket::listen_unix(b, &socket)
            .map_err(|e| format!("{}: {e}", socket.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("{}: {e}", socket.display()))?;
        if let Some(record) = step.obj.get("record") {
            let record = self.subst(b, None, record, true);
            let path = dir.join(format!("{name}.record.json"));
            eitri::fs::write(b, &path, record.to_string())
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        self.runner_links.insert(name, listener);
        Ok(())
    }

    /// `runner_accept`: the hub's dial to runner `runner` becomes connection `conn` (default: the runner's name), within
    /// `within_ms`. Its lines are the hub's frames; what `send` writes on it is the runner's.
    fn runner_accept(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let name = str_of(&step.obj, "runner")
            .ok_or("runner_accept needs \"runner\"")?
            .to_string();
        let conn = str_of(&step.obj, "conn").unwrap_or(&name).to_string();
        let listener = self.runner_links.get(&name).ok_or_else(|| {
            format!("no runner {name:?} listens: a `runner_listen` step comes first")
        })?;
        let mut deadline = hub::Deadline::new(ms(&step.obj, "within_ms", 10_000), None);
        let stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let left = deadline.left(b);
                    if left.is_zero() {
                        return Err(format!("the hub did not dial runner {name:?} in time"));
                    }
                    // the connection is the event: the descriptor says it can be accepted from
                    readable(
                        std::os::fd::AsRawFd::as_raw_fd(listener),
                        left.min(hub::SLICE),
                    );
                }
                Err(e) => return Err(format!("runner {name:?}: {e}")),
            }
        };
        stream
            .set_nonblocking(false)
            .map_err(|e| format!("runner {name:?}: {e}"))?;
        self.conns.insert(conn, Conn::from_stream(stream)?);
        Ok(())
    }

    fn write_file(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let path = PathBuf::from(self.text(b, idx, step, "path")?);
        // "json" writes a JSON value (with `$repeat` expanded: a multi-megabyte answer without a multi-megabyte row)
        let text = match step.obj.get("json") {
            Some(j) => repeat(&self.subst(b, idx, j, true))?.to_string(),
            None => self.text(b, idx, step, "text")?,
        };
        if let Some(parent) = path.parent() {
            eitri::fs::create_dir_all(b, parent)
                .map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        // An existing file is written where it stands: a row that rewrites a lock file the hub holds must keep its
        // inode (a replaced file would carry no lock), as the `std::fs::write` this step began with did. That empties
        // the file first, and a hub that reads it then sees an empty one; `replace` gives the new text in one step.
        let replace = step.obj.get("replace").and_then(Value::as_bool);
        let written = if replace.unwrap_or(false) {
            eitri::replace_file(b, &path, text.as_bytes()).map_err(|e| e.to_string())
        } else if eitri::fs::present(b, &path) {
            eitri::fs::write_in_place(b, &path, text).map_err(|e| e.to_string())
        } else {
            eitri::fs::write(b, &path, text).map_err(|e| e.to_string())
        };
        written.map_err(|e| format!("{}: {e}", path.display()))?;
        if let Some(mode) = str_of(&step.obj, "mode") {
            let mode = u32::from_str_radix(mode, 8)
                .map_err(|_| format!("\"mode\" is octal, not {mode:?}"))?;
            eitri::fs::set_permissions(b, &path, std::fs::Permissions::from_mode(mode))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(())
    }

    /// No file matching `paths` contains `absent`.
    fn file_grep(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let paths = self.strings(b, idx, step, "paths")?;
        let absent = self.text(b, idx, step, "absent")?;
        crate::http::file_grep_absent(b, &paths, absent.as_bytes())
    }

    /// `sqlite`: the statements of `sql_file` and `sql` written into the file at `path`, then `query` read on a
    /// read-only probe. The write never comes from a second writer of a live store: a new file is seeded
    /// (`urdr::seed`), an existing one that no writer holds is written under its writer lease (`urdr::seed_into`), and
    /// one that a store of a running hub holds is written by that store's owner (`__test_sql`).
    fn sqlite(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let path = PathBuf::from(self.text(b, idx, step, "path")?);
        if let Some(parent) = path.parent() {
            eitri::fs::create_dir_all(b, parent).map_err(|e| e.to_string())?;
        }
        // "sql_file": a file of statements first (a schema's DDL, such as fixtures/work-db.sql)
        let mut script = String::new();
        if step.obj.contains_key("sql_file") {
            let file = self.text(b, idx, step, "sql_file")?;
            let sql = eitri::fs::read_to_string(b, &file).map_err(|e| format!("{file}: {e}"))?;
            script.push_str(&sql);
            script.push('\n');
        }
        for sql in self.strings(b, idx, step, "sql")? {
            script.push_str(&sql);
            script.push_str(";\n");
        }
        if !script.is_empty() {
            self.write_sql(b, &path, &script)?;
        }
        if step.obj.contains_key("query") {
            let sql = self.text(b, idx, step, "query")?;
            let db = urdr::open_probe(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let rows = query_rows(&db, &sql).map_err(|e| format!("{sql}: {e}"))?;
            let pattern = self.subst(
                b,
                idx,
                step.obj.get("expect").ok_or("\"query\" needs \"expect\"")?,
                false,
            );
            matcher::matches(&pattern, &rows, &mut self.caps).map_err(|e| format!("{sql}: {e}"))?;
        }
        Ok(())
    }

    /// SCRIPT written into the file at PATH by the one writer it may have ([`Self::sqlite`]). The file's lease says who
    /// that is: a refused lease (nothing is written then) means that a store of a live hub holds the file.
    fn write_sql(&mut self, b: &saman::Blocking, path: &Path, script: &str) -> R {
        let there = eitri::fs::exists(b, path).map_err(|e| format!("{}: {e}", path.display()))?;
        let seeded = if there {
            urdr::seed_into(b, path, script)
        } else {
            urdr::seed(b, path, script)
        };
        let leased = match seeded {
            Ok(()) => return Ok(()),
            Err(e @ urdr::Error::Leased { .. }) => format!("{}: {e}", path.display()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let i = self
            .hubs
            .iter_mut()
            .position(|h| path.starts_with(h.root.path()) && h.exited().is_none())
            .ok_or(leased)?;
        let store = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("{}: no file name", path.display()))?
            .to_string();
        let hub = &self.hubs[i];
        let mut conn = Conn::open(b, &hub.socket, Duration::from_secs(2))?;
        conn.hub_pid = Some(hub.pid);
        let cap = hub.cap();
        Self::do_hello(b, &mut conn, &cap, &HelloSpec::user(), &mut self.caps, None)?;
        let req = json!({"id": "sql", "method": "__test_sql", "params": {"store": store, "sql": [script]}});
        conn.send_bytes(format!("{req}\n").as_bytes())?;
        let want = json!({"id": "sql", "result": {"store": store}});
        conn.expect(b, &want, Duration::from_secs(10), &mut Captures::default())
            .map(drop)
            .map_err(|e| format!("{}: __test_sql: {e}", path.display()))
    }

    /// The window of a wait of the row: the own time of the processes it depends on ([`hub::watched`]), which are the hub
    /// of IDX and the programs that it started, the child of every connection (a bridge), and every process the row
    /// spawned.
    fn window(&self, within: Duration, idx: Option<usize>) -> hub::Deadline {
        let hub = idx.and_then(|i| self.hubs.get(i)).map(|h| h.pid);
        let conns = self.conns.values().map(Conn::child_pid);
        let spawned = self.spawned.values().map(|c| Some(c.id()));
        hub::Deadline::watching(within, hub::watched(hub, conns.chain(spawned))).of_hub(hub)
    }

    /// `spawn_conn`: a child whose stdin and stdout are connection `conn`.  `env` is its whole environment (`{}` is
    /// empty, never the harness's); its stderr goes to `spawn-conn-CONN.err` in the current root (the report reads it).
    fn spawn_conn(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let argv = self.strings(b, idx, step, "argv")?;
        let (prog, rest) = argv.split_first().ok_or("\"argv\" needs a program")?;
        let name = str_of(&step.obj, "conn").unwrap_or("c").to_string();
        let mut cmd = Command::new(prog);
        cmd.args(rest)
            .env_clear()
            .envs(self.env_pairs(b, idx, step)?);
        if step.obj.contains_key("cwd") {
            cmd.current_dir(self.text(b, idx, step, "cwd")?);
        }
        let stderr = match self.current_root(None)? {
            Some(root) => {
                let err = root.path().join(format!("spawn-conn-{name}.err"));
                let file = eitri::open_append(b, &err, Some(0o644))
                    .map_err(|e| format!("{}: {e}", err.display()))?;
                Io::file(std::os::fd::OwnedFd::from(file))
            }
            None => Io::Null,
        };
        let child = cmd
            .spawn(b, Io::Pipe, Io::Pipe, stderr)
            .map_err(|e| format!("cannot start {prog}: {e}"))?;
        let mut conn = Conn::from_child(child)?;
        // a bridge's wait is on the hub it works with: the window counts that hub's own time ([`hub::Deadline`])
        conn.hub_pid = idx.and_then(|i| self.hubs.get(i)).map(|h| h.pid);
        self.conns.insert(name, conn);
        Ok(())
    }

    /// `control`: one request (`method`) on the hub's control socket, a line each way (the socket's own protocol, no
    /// hello); its whole answer must match the pattern `expect` (default: any object with a `result`).
    fn control(&mut self, b: &saman::Blocking, step: &Step) -> R {
        use std::io::{BufRead, Write};
        let idx = self.hub_index(step.obj.get("hub").and_then(Value::as_str))?;
        let socket = self
            .vars_of(b, Some(idx))
            .get("SOCKET")
            .cloned()
            .ok_or("the hub has no $SOCKET")?;
        let ctl = runstav::paths::ctl_path(Path::new(&socket));
        let method = self.text(b, Some(idx), step, "method")?;
        let mut stream =
            eitri::socket::connect_unix(b, &ctl).map_err(|e| format!("{}: {e}", ctl.display()))?;
        let within = ms(&step.obj, "within_ms", 5000);
        stream
            .set_read_timeout(Some(within))
            .map_err(|e| e.to_string())?;
        let line = json!({"id": 1, "method": method}).to_string();
        stream
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|e| format!("send: {e}"))?;
        let mut answer = String::new();
        std::io::BufReader::new(&stream)
            .read_line(&mut answer)
            .map_err(|e| format!("no answer to {method} in {within:?}: {e}"))?;
        let got: Value =
            serde_json::from_str(&answer).map_err(|e| format!("{method}: {e}: {answer}"))?;
        let pattern = self.subst(
            b,
            Some(idx),
            step.obj.get("expect").unwrap_or(&json!({"result": "$any"})),
            false,
        );
        matcher::matches(&pattern, &got, &mut self.caps).map_err(|e| format!("{method}: {e}"))
    }

    /// `capture_file`: read a JSON file (waiting up to `within_ms`, 5000, for it to exist and parse) and capture the
    /// value at `json_path` (dot-separated keys and array indexes; absent or `$` is the whole file).
    fn capture_file(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let path = self.text(b, idx, step, "path")?;
        let name = str_of(&step.obj, "capture")
            .ok_or("\"capture\" names the value")?
            .to_string();
        let jp = str_of(&step.obj, "json_path").unwrap_or("$");
        let mut deadline = self.window(ms(&step.obj, "within_ms", 5000), idx);
        loop {
            // the watch is made before the look, so a change in between is never missed
            let folder = watch_near(b, Path::new(&path))?;
            let got = eitri::fs::read_to_string(b, &path)
                .map_err(|e| format!("{path}: {e}"))
                .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| format!("{path}: {e}")))
                .and_then(|v| {
                    json_at(&v, jp)
                        .cloned()
                        .ok_or_else(|| format!("{path} has nothing at {jp:?}"))
                });
            match got {
                Ok(v) => {
                    self.caps.0.insert(name.clone(), v);
                    return Ok(());
                }
                Err(e) => {
                    let left = deadline.left(b);
                    if left.is_zero() {
                        return Err(e);
                    }
                    folder.word(b, Some(left.min(hub::SLICE)));
                }
            }
        }
    }

    fn pid(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let name = str_of(&step.obj, "capture")
            .ok_or("\"capture\" names the pid")?
            .to_string();
        let pid = self
            .caps
            .0
            .get(&name)
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("no pid captured as {name:?}"))? as u32;
        let want = step
            .obj
            .get("alive")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let within = ms(&step.obj, "within_ms", 5000);
        let mut deadline = hub::Deadline::new(within, None);
        while self.process_alive(b, Some(&name), pid) != want {
            let left = deadline.left(b);
            if left.is_zero() {
                return Err(format!(
                    "pid {pid} ({name}) is {} {}",
                    if want { "not running" } else { "still running" },
                    deadline.ended(within).replace("within", "after")
                ));
            }
            if want {
                // nothing announces that a known pid starts: this look stays a poll (counted in `state_later`)
                stund::sleep_blocking(Duration::from_millis(20));
            } else {
                // the process's end is the event (its pidfd); the slice only asks the window's budget again
                crate::wait::ends(pid, Some(left.min(hub::SLICE)));
            }
        }
        // "stays_for_ms": and it is still there that long after (a signal sent a moment ago has landed by then): its end
        // within that time is the event that fails the step
        if want
            && let Some(stay) = step.obj.get("stays_for_ms").and_then(Value::as_u64)
            && crate::wait::ends(pid, Some(Duration::from_millis(stay)))
        {
            return Err(format!("pid {pid} ({name}) ended within {stay} ms"));
        }
        Ok(())
    }

    fn measure(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let name = str_of(&step.obj, "name")
            .ok_or("\"name\" names the measurement")?
            .to_string();
        let repeat = step.obj.get("repeat").and_then(Value::as_u64).unwrap_or(1);
        let mut inner = Vec::new();
        for v in step
            .obj
            .get("steps")
            .and_then(Value::as_array)
            .ok_or("\"steps\" is an array of steps")?
        {
            let obj = v.as_object().ok_or("a step is an object")?.clone();
            let verb = str_of(&obj, "do").ok_or("a step needs \"do\"")?.to_string();
            inner.push(Step {
                line: step.line,
                verb,
                obj,
            });
        }
        let mut samples: Vec<f64> = Vec::new();
        for n in 0..repeat {
            let t = Instant::now();
            // the scenario looked at its time right before the first repeat
            let ran = if n == 0 {
                Ok(())
            } else {
                in_time("the next repeat")
            };
            let ran = ran.and_then(|()| {
                inner.iter().try_for_each(|s| {
                    self.step(b, s)
                        .map_err(|e| format!("in {} ({name}): {e}", s.verb))
                })
            });
            if let Err(e) = ran {
                let mean = match samples.len() {
                    0 => String::new(),
                    done => format!(
                        ", {:.1} ms each on average",
                        samples.iter().sum::<f64>() / done as f64
                    ),
                };
                self.repeats = Some(format!(
                    " in {name} after {} of {repeat} repeats{mean}",
                    samples.len()
                ));
                return Err(e);
            }
            samples.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        self.perf.push((name, samples));
        Ok(())
    }
}

enum Proof {
    Valid,
    Wrong,
    None,
    Replay(String),
}

struct HelloSpec {
    proof: Proof,
    proto: u64,
    class: Option<String>,
    error: Option<String>,
    /// A pattern the result must match.
    result: Option<Value>,
}

impl HelloSpec {
    /// The hello of a `"user"` connect: a valid proof, protocol 1, and the connection user class.
    fn user() -> HelloSpec {
        HelloSpec {
            proof: Proof::Valid,
            proto: 1,
            class: Some("user".into()),
            error: None,
            result: None,
        }
    }
}

/// The agent socket of session SID: `hub.sock` in its session dir (`<socket dir>/s/SID/`).
fn agent_socket(hub: &Hub, sid: &str) -> R<PathBuf> {
    runstav::paths::session_dir(&hub.env, &hub.socket, sid)
        .map(|d| d.join(runstav::paths::SESSION_HUB_SOCKET))
        .map_err(|e| e.to_string())
}

mod entries;
mod journal_http;
mod store;
#[cfg(test)]
mod tests;
