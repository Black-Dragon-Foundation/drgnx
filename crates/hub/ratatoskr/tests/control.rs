//! The control plane against the real binary: a hub whose runtime is blocked still answers on its control socket, ends on
//! `restart` in bounded time with its stores written and its process groups gone, accepts at the descriptor limit, and
//! serves the two MCP tools to an outside agent through its bridge. Each hub is in its own temporary root (`support`).
//! The rows need the test hooks (`__test_block_workers`, `__test_group`, `__test_nofile`, `--test-control-panic`).
#![cfg(feature = "test-hooks")]

use crate::support::{BIN, Client, FAILED_AFTER, Hub, Root};
use holl::proc::{Command, Io};
use kvedja::control::client::{ask, ctl_of};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// How long a control answer may take while the runtime is blocked: the control thread polls at 100 ms, and waits for
/// nothing else.
const ANSWER_WITHIN: Duration = Duration::from_millis(100);

fn started(b: &saman::Blocking, root: &Root) -> (Hub, PathBuf, PathBuf) {
    let socket = root.socket(b);
    let mut hub = Hub::start(b, root, 1);
    hub.wait_ready(b, &socket);
    // these rows block the hub's workers on purpose (`__test_block_workers`): its stall line is what they expect
    hub.stall_expected();
    let ctl = ctl_of(&socket);
    (hub, socket, ctl)
}

/// Both workers of the hub held in sync work for MS ms, from a moment after this returns.
fn block_workers(b: &saman::Blocking, socket: &Path, ms: u64) {
    let mut c = Client::open(b, socket);
    c.send(json!({"id": 1, "method": "__test_block_workers", "params": {"ms": ms}}));
    let (answer, _) = c.answer(1);
    assert_eq!(answer["result"], json!(true), "{answer}");
}

/// [`block_workers`] that holds until a dump the user asked for is written (MS only guards a dump that never comes): the
/// stall lasts as long as the row needs it, whatever the machine's speed.
fn block_workers_until_dump(b: &saman::Blocking, socket: &Path, ms: u64) {
    let mut c = Client::open(b, socket);
    c.send(json!({"id": 1, "method": "__test_block_workers",
        "params": {"ms": ms, "until_dump": true}}));
    let (answer, _) = c.answer(1);
    assert_eq!(answer["result"], json!(true), "{answer}");
}

/// The control socket's `status` once both canaries read as stale, and how long that answer took.
fn stale_status(b2: &saman::Blocking, ctl: &Path) -> (Value, Duration) {
    skuld::wait_until("both canaries read as stale", 30, || {
        let began = stund::real::instant();
        let s = ask(b2, ctl, "status", Duration::from_secs(5)).ok()?;
        let took = began.elapsed();
        let stale = s["beats"]
            .as_array()?
            .iter()
            .filter(|b| b["name"].as_str().is_some_and(|n| n.starts_with("canary")))
            .filter(|b| b["stale"] == json!(true))
            .count();
        (stale == 2).then_some((s, took))
    })
}

#[test]
fn status_answers_while_every_worker_is_blocked() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, ctl) = started(b, &root);
        block_workers(b, &socket, 4000);
        let (status, took) = stale_status(b, &ctl);
        assert!(took < ANSWER_WITHIN, "status took {took:?}: {status}");
        assert_eq!(status["stalled"], json!(true), "{status}");
        assert_eq!(status["ready"], json!(true));
        let ping_began = stund::real::instant();
        let pong = ask(b, &ctl, "ping", Duration::from_secs(5)).unwrap();
        assert!(ping_began.elapsed() < ANSWER_WITHIN);
        assert_eq!(pong["pong"], json!(true));
        let health = ask(b, &ctl, "health", Duration::from_secs(5)).unwrap();
        assert_eq!(health["ok"], json!(false), "{health}");
        hub.end(b);
    })
    .unwrap();
}

/// Whether the process PID is gone: no such process, or a zombie its parent never waited for.
#[cfg(target_os = "linux")]
fn gone(b: &saman::Blocking, pid: u32) -> bool {
    match eitri::fs::read_to_string(b, format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z')),
    }
}

#[cfg(target_os = "linux")]
#[test]
fn forced_restart_drains_stores_and_reaps_groups() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        // the orderly stop never ends (`--test-hold-stop`, no SIGUSR2 comes): it cannot end in the 10 s a stop gets
        let mut hub = Hub::start_with(b, &root, 1, &["--test-hold-stop"]);
        hub.wait_ready(b, &socket);
        let ctl = ctl_of(&socket);
        let mut c = Client::open(b, &socket);
        c.send(json!({"id": 1, "method": "__test_group"}));
        let (answer, _) = c.answer(1);
        let group = answer["result"]["pid"].as_u64().expect("a pid") as u32;
        assert!(!gone(b, group), "the group runs");
        let asked = stund::real::instant();
        ask(b, &ctl, "restart", Duration::from_secs(5)).unwrap();
        let status = hub.wait_exit(b);
        // 10 s for the orderly stop, 5 s for the drains, and the process groups
        assert_eq!(status.code(), Some(75), "{status:?}");
        assert!(
            asked.elapsed() < Duration::from_secs(25),
            "ended after {:?}",
            asked.elapsed()
        );
        // the hub's log says what the forced end did to each group
        let logs: String = eitri::fs::read_dir(b, root.log_dir())
            .unwrap()
            .map(|e| eitri::fs::read_to_string(b, e.unwrap().path()).unwrap_or_default())
            .collect();
        assert!(
            logs.contains("the forced end ended the process group"),
            "the forced end found no group to end: {logs}"
        );
        skuld::wait_until("the process group is gone", 30, || {
            gone(b, group).then_some(())
        });
        // the stores' files are whole: the hub that ends starts again on them
        let mut again = Hub::start(b, &root, 2);
        again.wait_ready(b, &root.socket(b));
        again.end(b);
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn control_socket_accepts_at_the_fd_limit() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, ctl) = started(b, &root);
        let mut c = Client::open(b, &socket);
        // the limit leaves room for what the hub's other threads open meanwhile (a log, a store, a timer): while the
        // limit is tight, one of them can take the control thread's reserve descriptor with an `accept` that hits the
        // limit, and the reserve is opened again only at the thread's next turn with a free descriptor. The order that
        // the row needs is: reserve held, then every descriptor taken. With 64 spare no `accept` meets the limit before
        // the exhaust, and each status answer below comes from a turn that began with the reserve open.
        c.send(json!({"id": 1, "method": "__test_nofile", "params": {"spare": 64}}));
        let (answer, _) = c.answer(1);
        let limit = answer["result"]["limit"].as_u64().expect("a limit");
        // the control thread has read the new limit
        skuld::wait_until("status shows the new limit", 30, || {
            let s = ask(b, &ctl, "status", Duration::from_secs(5)).ok()?;
            (s["fd_limit"] == json!(limit)).then_some(s)
        });
        // the hub opens every descriptor the limit allows: no `accept` can succeed any more
        c.send(json!({"id": 2, "method": "__test_nofile", "params": {"exhaust": true}}));
        let (answer, _) = c.answer(2);
        assert!(answer["result"]["exhausted"].is_u64(), "{answer}");
        // and the control socket still answers: the reserve's descriptor is the client's
        let status = ask(b, &ctl, "status", Duration::from_secs(5)).unwrap();
        assert_eq!(status["fd_limit"], json!(limit), "{status}");
        assert_eq!(status["ready"], json!(true), "{status}");
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn a_control_thread_panic_ends_the_process_with_70() {
    saman::entry(|b| {
        let root = Root::new(b);
        let mut hub = Hub::start_with(b, &root, 1, &["--test-control-panic"]);
        assert_eq!(hub.wait_exit(b).code(), Some(70));
        hub.end(b);
    })
    .unwrap();
}

/// An outside agent's bridge on the hub, its stdio as lines (the fault drill uses it too, `drill_fsync`).
pub(crate) struct Bridge {
    child: draugr::StdChild,
    stdin: std::process::ChildStdin,
    lines: Receiver<Value>,
}

impl Bridge {
    pub(crate) fn start(b2: &saman::Blocking, root: &Root) -> Bridge {
        Bridge::start_in(b2, root, root.dir.path())
    }

    /// The bridge of an outside agent that works in the folder DIR.
    pub(crate) fn start_in(b2: &saman::Blocking, root: &Root, dir: &std::path::Path) -> Bridge {
        Bridge::start_as(b2, root, dir, "test")
    }

    /// The bridge of an agent of KIND.
    pub(crate) fn start_as(
        b2: &saman::Blocking,
        root: &Root,
        dir: &std::path::Path,
        kind: &str,
    ) -> Bridge {
        let mut child = Command::new(BIN)
            .args(["mcp-bridge", "--outside", "--kind", kind])
            .env_clear()
            .envs(root.vars())
            .current_dir(dir)
            .spawn(b2, Io::Pipe, Io::Pipe, Io::Inherit)
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        saman::spawn_thread("bridge-lines", move |_b| {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(v).is_err()
                {
                    return;
                }
            }
        })
        .unwrap();
        Bridge {
            child,
            stdin,
            lines,
        }
    }

    pub(crate) fn send(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// The answer with ID, within WITHIN; the lines before it are dropped.
    pub(crate) fn answer(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        within: Duration,
    ) -> Result<Value, std::sync::mpsc::RecvTimeoutError> {
        let end = stund::real::instant() + within;
        loop {
            let left = end.saturating_duration_since(stund::real::instant());
            let v = saman::recv_timeout(b, &self.lines, left)?;
            if v["id"] == json!(id) {
                return Ok(v);
            }
        }
    }

    /// [`Bridge::answer`] that must come within WITHIN from HUB, of ROOT. A late one fails the test with what names the
    /// cause: the hub's evidence as it was at the bound, and how long the answer then took.
    pub(crate) fn answer_in_time(
        &mut self,
        b: &saman::Blocking,
        (hub, root): (&Hub, &Root),
        id: u64,
        within: Duration,
    ) -> Value {
        let asked = stund::real::instant();
        if let Ok(answer) = self.answer(b, id, within) {
            return answer;
        }
        hub.say_evidence(b, root);
        let late = self.answer(b, id, FAILED_AFTER);
        panic!(
            "no answer {id} within {within:?}; after {:?}: {late:?}",
            asked.elapsed()
        );
    }

    pub(crate) fn handshake(&mut self, b: &saman::Blocking) -> Vec<String> {
        self.send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "control-test", "version": "0"}}}),
        );
        self.answer(b, 1, FAILED_AFTER)
            .expect("initialize answered");
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        self.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let list = self
            .answer(b, 2, FAILED_AFTER)
            .expect("tools/list answered");
        list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect()
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        annall::done(self.child.kill(), "bridge");
        annall::done(self.child.wait(), "bridge");
    }
}

pub(crate) fn tool_text(answer: &Value) -> String {
    answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn hub_status_answers_while_every_worker_is_blocked() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, ctl) = started(b, &root);
        let mut bridge = Bridge::start(b, &root);
        let tools = bridge.handshake(b);
        assert!(tools.iter().any(|t| t == "hub"), "hub is not in {tools:?}");
        block_workers(b, &socket, 6000);
        stale_status(b, &ctl);
        bridge.send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "hub", "arguments": {"op": "status"}}}));
        // within a second of real time
        let answer = bridge.answer_in_time(b, (&hub, &root), 3, Duration::from_secs(1));
        let text = tool_text(&answer);
        let status: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
        assert_eq!(status["stalled"], json!(true), "{text}");
        assert!(text.contains("canary-0"), "{text}");
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn hub_stacks_returns_a_dump_path_during_a_stall() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, ctl) = started(b, &root);
        let mut bridge = Bridge::start(b, &root);
        bridge.handshake(b);
        block_workers_until_dump(b, &socket, 30_000);
        stale_status(b, &ctl);
        bridge.send(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "hub", "arguments": {"op": "stacks"}}}));
        let answer = bridge.answer_in_time(b, (&hub, &root), 4, Duration::from_secs(15));
        let text = tool_text(&answer);
        let path = text.lines().next().unwrap_or_default();
        assert!(
            Path::new(path).starts_with(root.log_dir()),
            "{path} is not under {}",
            root.log_dir().display()
        );
        // the answer names the file; the dump thread writes it a moment later
        assert!(!dump_text(b, path).is_empty(), "{text}");
        if cfg!(target_os = "linux") {
            assert!(text.contains("ratatoskr stacks dump"), "{text}");
        }
        hub.end(b);
    })
    .unwrap();
}

/// The queue of the jobs is in the jobs service's process: the hub's own `status` has none, the service's has it, and the
/// two places where a person reads the hub's state have both: `hub op=status` of an outside agent, and the dump that the
/// user asks for, which names the dump of the service too.
#[test]
fn status_and_the_dump_say_how_the_queue_of_the_jobs_service_is() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        c.send(json!({"id": 1, "method": "services/list"}));
        let (listed, _) = c.answer(1);
        let all = listed["result"]["services"].as_array().cloned();
        let jobs = all
            .unwrap_or_default()
            .into_iter()
            .find(|s| s["service"] == "runners")
            .unwrap_or_else(|| panic!("the hub has no jobs service: {listed}"));
        let queue_of = |status: &Value| {
            assert!(status["runners_queue"].is_u64(), "{status}");
            assert!(status["jobs_writer"].is_object(), "{status}");
            assert_eq!(status["pid"], jobs["pid"], "{status}");
        };

        let own = ask(b, &ctl_of(&socket), "status", FAILED_AFTER).unwrap();
        assert_eq!(own["runners_queue"], Value::Null, "{own}");
        assert_eq!(own["jobs_writer"], Value::Null, "{own}");
        let service = ctl_of(&runstav::paths::service_socket(&socket, "runners"));
        queue_of(&ask(b, &service, "status", FAILED_AFTER).unwrap());

        let mut bridge = Bridge::start(b, &root);
        bridge.handshake(b);
        bridge.send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "hub", "arguments": {"op": "status"}}}));
        let text = tool_text(&bridge.answer_in_time(b, (&hub, &root), 3, FAILED_AFTER));
        let both: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
        assert_eq!(both["runners_queue"], Value::Null, "{text}");
        queue_of(&both["jobs_service"]);

        let made = ask(b, &ctl_of(&socket), "stacks", FAILED_AFTER).unwrap();
        let path = made["path"].as_str().expect("a path").to_owned();
        let said = skuld::wait_until("the dump names the service's own", 30, || {
            let text = dump_text(b, &path);
            text.contains("its own dump: ").then_some(text)
        });
        assert!(said.contains(&format!("pid {}", jobs["pid"])), "{said}");
        assert!(
            said.contains("messages waiting for its runners queue: "),
            "{said}"
        );
        let theirs = said
            .lines()
            .find_map(|line| line.trim().strip_prefix("its own dump: "))
            .expect("the line of the service's dump");
        assert!(theirs.contains("/service/runners/"), "{theirs}");
        assert!(dump_text(b, theirs).contains("ratatoskr stacks dump"));
        hub.end(b);
    })
    .unwrap();
}

/// `debug memory --json` run in ROOT: its exit and what it printed.
fn debug_memory(b: &saman::Blocking, root: &Root) -> (bool, Value) {
    let out = Command::new(BIN)
        .args(["debug", "memory", "--json"])
        .env_clear()
        .envs(root.vars())
        .output(b)
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let all = serde_json::from_str(&said)
        .unwrap_or_else(|e| panic!("{e}: {said}{}", String::from_utf8_lossy(&out.stderr)));
    (out.status.success(), all)
}

/// The hub, the search and the runners' service each say their memory on their control sockets; a process that is down
/// has its reason in its place.
#[test]
fn debug_memory_shows_the_three_processes() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        for name in ["index", "runners"] {
            let ctl = ctl_of(&runstav::paths::service_socket(&socket, name));
            skuld::wait_until("the service answers on its control socket", 30, || {
                ask(b, &ctl, "ping", FAILED_AFTER).ok()
            });
        }
        let (ok, all) = debug_memory(b, &root);
        assert!(ok, "{all}");
        for name in ["hub", "index", "runners"] {
            assert!(all[name]["private"].as_u64() > Some(0), "{name}: {all}");
            assert!(all[name]["owners"].is_array(), "{name}: {all}");
        }
        let sqlite = all["hub"]["owners"]
            .as_array()
            .and_then(|owners| owners.iter().find(|o| o["name"] == "sqlite"));
        assert!(sqlite.and_then(|o| o["bytes"].as_u64()) > Some(0), "{all}");
        hub.end(b);
        let (ok, all) = debug_memory(b, &root);
        assert!(!ok, "{all}");
        for name in ["hub", "index", "runners"] {
            assert!(all[name]["error"].is_string(), "{name}: {all}");
        }
    })
    .unwrap();
}

/// The dump file at PATH, once it exists.
fn dump_text(b: &saman::Blocking, path: &str) -> String {
    skuld::wait_until("the dump file is written", 30, || {
        eitri::fs::present(b, Path::new(path))
            .then(|| eitri::fs::read_to_string(b, path).unwrap_or_default())
    })
}

/// A task dump that holds a worker (`__test_dump_hold {ms}`: the next task dump holds one worker for MS) is the hub's own
/// work: `status` shows the hold with its cause, the hub is not stalled, no hang is counted, the count of holds is 1 after
/// it, and the stall file has no `stalled:` line (`hub.end` fails the test on one). Without the hold's excuse the late
/// canary reads as a stall, and the control watch counts a hang.
#[test]
fn a_task_dump_that_holds_the_runtime_is_the_hubs_own_work_and_no_stall() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let ctl = ctl_of(&socket);
        let mut c = Client::open(b, &socket);
        c.send(json!({"id": 1, "method": "__test_dump_hold", "params": {"ms": 1500}}));
        let (answer, _) = c.answer(1);
        assert_eq!(answer["result"], json!(true), "{answer}");
        let asked = ask(b, &ctl, "stacks", Duration::from_secs(5)).unwrap();
        let path = asked["path"].as_str().expect("a path").to_owned();
        // while the dump holds the worker: the hold is shown, with its cause and age, and the hub is not stalled
        let during = skuld::wait_until("the hold is shown", 30, || {
            let s = ask(b, &ctl, "status", Duration::from_secs(5)).ok()?;
            (s["own_work"]["now"]["cause"] == json!("task dump")).then_some(s)
        });
        assert!(during["own_work"]["now"]["age_ms"].is_u64(), "{during}");
        assert_eq!(during["stalled"], json!(false), "{during}");
        let text = dump_text(b, &path);
        // the part shows the hold and its count too (the dump is written while the hold lasts or just after)
        assert!(text.contains("== own work =="), "{text}");
        let after = ask(b, &ctl, "status", Duration::from_secs(5)).unwrap();
        assert_eq!(after["own_work"]["holds"]["task dump"], json!(1), "{after}");
        assert_eq!(after["stalled"], json!(false), "{after}");
        assert_eq!(after["hang_restarts_in_the_last_hour"], json!(0), "{after}");
        hub.end(b);
    })
    .unwrap();
}

/// A real stall: the workers are held in polls of a named task. The task part of the dump is not started (tokio's dump
/// cannot finish while a worker is held), says why and names the task; the workers part names it too, and no hold is made.
#[test]
fn a_dump_during_a_real_stall_does_not_start_the_task_dump() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, ctl) = started(b, &root);
        block_workers_until_dump(b, &socket, 30_000);
        // the status taken in the stall, before the dump that ends it
        let (status, _) = stale_status(b, &ctl);
        let asked = ask(b, &ctl, "stacks", Duration::from_secs(5)).unwrap();
        let text = dump_text(b, asked["path"].as_str().expect("a path"));
        if cfg!(target_os = "linux") {
            assert!(text.contains("== runtime tasks ==\nnot run:"), "{text}");
            assert!(text.contains("test:block"), "{text}");
        }
        assert_eq!(status["stalled"], json!(true), "{status}");
        assert_eq!(status["own_work"]["holds"], json!({}), "{status}");
        hub.end(b);
    })
    .unwrap();
}

/// A bound outside agent claims a task that it made with no card, and its `complete` puts the task into review, which
/// the user ends. `claim` of `work` is for a job's task: for a task of the tracker it is an error that says what to call.
#[test]
fn an_outside_agent_claims_the_task_it_made_without_a_card() {
    saman::entry(|b| {
        let root = Root::new(b);
        let proj = root.dir.path().join("h/proj");
        eitri::fs::create_dir_all(b, &proj).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "--allow-empty", "-m", "one"],
        ] {
            let st = holl::proc::Command::new("git").arg("-C").arg(&proj).args(args).status(b).unwrap();
            assert!(st.success());
        }
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &root.socket(b));
        let socket = root.socket(b);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        c.send(json!({"id": 1, "method": "outside/bind", "params": {"kind": "test", "root": proj, "role": "worker"}}));
        assert!(c.answer(1).0["error"].is_null());
        let mut bridge = Bridge::start_in(b, &root, &proj);
        bridge.handshake(b);
        let mut id = 10u64;
        let mut work = |b: &saman::Blocking, op: &str, args: Value| {
            id += 1;
            bridge.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                               "params": {"name": "work", "arguments": {"op": op, "args": args}}}));
            let answer = bridge.answer(b, id, FAILED_AFTER).unwrap();
            let said = answer["result"]["content"][0]["text"].as_str().unwrap_or_default().to_owned();
            (answer["result"]["isError"] == true, said)
        };
        let (failed, said) = work(b, "task_create", json!({"title": "mine", "body": "b", "acceptance": "a"}));
        assert!(!failed, "{said}");
        let task = said.split_whitespace().find(|w| w.starts_with("task:")).unwrap().to_owned();
        let (failed, said) = work(b, "job_claim", json!({"task": task, "seen_version": 0}));
        assert!(failed && said.contains("task_claim"), "{said}");
        let (failed, said) = work(b, "task_claim", json!({"id": task}));
        assert!(!failed && !said.contains("card"), "{said}");
        let (failed, said) = work(b, "task_complete", json!({"id": task, "lease": 1}));
        assert!(!failed, "{said}");
        let (failed, said) = work(b, "task_get", json!({"id": task}));
        assert!(!failed && said.contains("in-review"), "{said}");
        hub.end(b);
    })
    .unwrap();
}
