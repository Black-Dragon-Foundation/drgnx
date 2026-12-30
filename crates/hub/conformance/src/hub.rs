//! Hubs under test (a process in its own temporary root) and the connections to them.

use crate::matcher::{self, Captures};
use draugr::StdChild as Child;
use hmac::{Hmac, KeyInit, Mac};
use runstav::paths::{self, Env};
use serde_json::Value;
use sha2::Sha256;
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use stig::Xdg;
use stofn::proc::{Command, Io};
use stund::Instant;

// ---------------------------------------------------------------- proofs (an implementation independent of any hub)

fn hmac_hex(key: &str, message: &str) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_bytes())
        .expect("HMAC takes any key length");
    mac.update(message.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The client's proof: HMAC-SHA256 keyed with the cap's 64 hex digits as ASCII, over both nonces.
pub fn client_proof(cap: &str, hub_nonce: &str, client_nonce: &str) -> String {
    hmac_hex(cap, &format!("drgnx-hub client {hub_nonce} {client_nonce}"))
}

/// The hub's proof back, which it sends only after a valid client proof.
pub fn hub_proof(cap: &str, client_nonce: &str, hub_nonce: &str) -> String {
    hmac_hex(cap, &format!("drgnx-hub hub {client_nonce} {hub_nonce}"))
}

pub fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("the OS random source");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---------------------------------------------------------------- the root every hub lives in

/// `/tmp/rtsk-XXXXXX/` with `home run state data config cache tmp`: `/tmp`, not `$TMPDIR`, so macOS socket paths stay short
/// (under its true name, `/private/tmp` on macOS).
/// `DRGNX_CONFORMANCE_ROOTS=DIR/PREFIX` makes them `DIR/PREFIXXXXXXX/` instead (a short DIR: the socket path must stay
/// within 103 bytes).
pub struct Root {
    dir: tempfile::TempDir,
}

/// A scenario hub's log level when the caller sets none: info, and a session's turn stages at debug (sending, the
/// snapshot before it, the prompt written, each update read and applied), and the stages of the long request paths
/// (`ratatoskr::stages`: a fork, a session's launch, a tool call), so a failure's log tail names the stage.
pub const HUB_LOG: &str = "info,einherjar::session=debug,ratatoskr::stages=debug";

impl Root {
    pub(crate) fn new(b: &saman::Blocking) -> Result<Arc<Root>, String> {
        let roots = stig::var_os("DRGNX_CONFORMANCE_ROOTS").map(PathBuf::from);
        let (parent, prefix) = match &roots {
            Some(r) => (
                r.parent().unwrap_or(Path::new("/")),
                r.file_name().unwrap_or_default(),
            ),
            None => (Path::new("/tmp"), std::ffi::OsStr::new("rtsk-")),
        };
        // The parent's true name, once: on macOS `/tmp` is a link to `/private/tmp`, and the hub refuses a link in a
        // path it opens and reports the true names, so `$ROOT` must be one already.
        let parent = eitri::fs::canonicalize(b, parent)
            .map_err(|e| format!("cannot resolve {}: {e}", parent.display()))?;
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(&parent)
            .map_err(|e| format!("cannot make a root in {}: {e}", parent.display()))?;
        for sub in ["home", "run", "state", "data", "config", "cache", "tmp"] {
            eitri::fs::create_dir(b, dir.path().join(sub))
                .map_err(|e| format!("cannot make {sub} in the root: {e}"))?;
        }
        eitri::fs::set_permissions(
            b,
            dir.path().join("run"),
            std::fs::Permissions::from_mode(0o700),
        )
        .map_err(|e| e.to_string())?;
        Ok(Arc::new(Root { dir }))
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The whole environment a hub or a CLI run gets (nothing else is inherited but `PATH`, `DBUS_SESSION_BUS_ADDRESS`, `DRGNX_PACK_LOCK` and
    /// `DRGNX_PACK_GRAMMARS` (the grammars a run was pointed at) and `DRGNX_RATATOSKR_LOG`, [`HUB_LOG`] when unset): every directory points into this root, so nothing reaches `~`.  The session bus is
    /// how a container job's podman reaches the user's systemd, which enforces the job's caps (the hub refuses the job
    /// without it; `XDG_RUNTIME_DIR` here is the root's, so podman cannot find the bus there).  `extra` wins.
    pub fn base_env(
        &self,
        b: &saman::Blocking,
        extra: Vec<(String, String)>,
    ) -> BTreeMap<String, String> {
        self.base_env_from(b, extra, stig::var)
    }

    /// [`Root::base_env`] with the caller's environment read through GET: the stand-in machine's files written, then
    /// [`Root::env_vars`].
    fn base_env_from(
        &self,
        b: &saman::Blocking,
        extra: Vec<(String, String)>,
        get: impl Fn(&str) -> Option<String>,
    ) -> BTreeMap<String, String> {
        // the stand-in machine the hub reads for the battery, the load and the disk floor: on AC, quiet, with room,
        // whatever the build machine's state (a full desktop disk paused tier 2 in the hub tests, 2026-11-24)
        let q = self.path().join("q");
        // a stand-in that is missing reads as the machine's own state: not fatal to the scenario
        annall::done(
            eitri::fs::create_dir_all(b, q.join("devices/system/cpu")),
            "make the stand-in machine's folder",
        );
        for (f, text) in [
            ("devices/system/cpu/online", "0-3\n"),
            ("loadavg", "0.00 0.00 0.00 1/100 1\n"),
            ("statvfs", "1099511627776 2199023255552\n"),
        ] {
            annall::done(
                eitri::fs::write(b, q.join(f), text),
                "write a stand-in machine file",
            );
        }
        self.quiet_machine(b);
        self.env_vars(extra, get)
    }

    /// The environment of [`Root::base_env`] alone, with the caller's environment read through GET: no file is
    /// written, so a step's variables ([`root_vars`]) are read with no blocking work.
    fn env_vars(
        &self,
        extra: Vec<(String, String)>,
        get: impl Fn(&str) -> Option<String>,
    ) -> BTreeMap<String, String> {
        let dir = |s: &str| self.path().join(s).to_string_lossy().into_owned();
        let mut vars: BTreeMap<String, String> = BTreeMap::new();
        for k in [
            "PATH",
            "DBUS_SESSION_BUS_ADDRESS",
            "DRGNX_PACK_LOCK",
            "DRGNX_PACK_GRAMMARS",
        ] {
            if let Some(v) = get(k) {
                vars.insert(k.into(), v);
            }
        }
        // the hub's log level: the caller's, else the turn's stages at debug, so a flaky row's log tail (printed on
        // a failure) names the stage a session stopped at
        vars.insert(
            "DRGNX_RATATOSKR_LOG".into(),
            stig::var("DRGNX_RATATOSKR_LOG")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| HUB_LOG.into()),
        );
        for (k, v) in [
            (stig::HOME_VAR, dir("home")),
            (Xdg::Runtime.var(), dir("run")),
            (Xdg::State.var(), dir("state")),
            (Xdg::Cache.var(), dir("cache")),
            (Xdg::Data.var(), dir("xdg-data")),
            (Xdg::Config.var(), dir("xdg-config")),
            ("DRGNX_DATA_DIR", dir("data")),
            ("DRGNX_CONFIG_DIR", dir("config")),
            ("TMPDIR", dir("tmp")),
            ("RATATOSKR_SUPERVISOR", "none".to_string()),
            // no hub of a scenario reads the login shell of the machine that runs it: one that means to sets its own
            ("SHELL", "/bin/false".to_string()),
            ("DRGNX_TEST_POWER_ROOT", dir("q")),
            // the hubs' stall detector writes here: [`stalls`] reads it, and a scenario whose hub stalled fails
            ("DRGNX_RATATOSKR_STALL_FILE", dir("stalls")),
        ] {
            vars.insert(k.into(), v);
        }
        // a panic of the hub names its site in the hub's log; a row's own value wins
        vars.insert("RUST_BACKTRACE".into(), "1".into());
        vars.extend(extra);
        vars
    }

    /// The hub's own machine facts (`test-machine.json` in the hub's exec folder, which a test-hooks hub reads): no
    /// pressure, room on the disk and in memory.  Without it admission reads the host's `/proc/pressure`, so a loaded
    /// build machine delays a row's job start (the sharded runs and the rel gate of 2026-12-07 lost rows to it).
    fn quiet_machine(&self, b: &saman::Blocking) {
        let exec = self.path().join("state/drgnx/hub/exec");
        annall::done(
            eitri::fs::create_dir_all(b, &exec),
            "make the hub's exec folder for its machine facts",
        );
        annall::done(
            eitri::fs::write(
                b,
                exec.join("test-machine.json"),
                r#"{
"disk_free_gb": 1000, "disk_total_gb": 2000, "mem_available_mib": 65536}"#,
            ),
            "write the hub's quiet machine facts",
        );
    }
}

/// The first line of ROOT's stall file that says a stall (`stalled: …`): a hub of this root held a runtime thread with a
/// task. None when no hub wrote one.
pub fn stalls(b: &saman::Blocking, root: &Root) -> Option<String> {
    eitri::fs::read_to_string(b, root.path().join("stalls"))
        .ok()?
        .lines()
        .find(|l| l.contains("stalled:"))
        .map(str::to_owned)
}

/// The variables of ROOT's paths (`$ROOT $SOCKET $CAP $LOCK …`): what a hub started there would use, whether or not
/// one runs (a `root` step, or a detached hub that `ensure` started).
pub fn root_vars(b: &saman::Blocking, root: &Root) -> BTreeMap<&'static str, String> {
    layout_vars(
        b,
        root,
        &Env {
            vars: root.env_vars(vec![], stig::var),
            uid: unsafe { libc::geteuid() },
        },
    )
}

/// The variables of ROOT's paths under the environment ENV.
fn layout_vars(b: &saman::Blocking, root: &Root, env: &Env) -> BTreeMap<&'static str, String> {
    let socket = paths::socket_path(b, env);
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let data = s(&paths::data_dir(env));
    let socket_dir = socket.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = socket
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut lock = socket.clone().into_os_string();
    lock.push(".lock");
    BTreeMap::from([
        ("ROOT", s(root.path())),
        (stig::HOME_VAR, s(&root.path().join("home"))),
        ("RUN", s(&root.path().join("run"))),
        ("STATE", s(&root.path().join("state").join("drgnx"))),
        ("DATA", data.trim_end_matches('/').to_string()),
        ("CONFIG", s(&root.path().join("config"))),
        ("SOCKET", s(&socket)),
        ("SOCKET_DIR", s(&socket_dir)),
        // where the Lisp backend of an older hub kept its socket and lock: a row plants leftovers there
        (
            "BACKEND_SOCKET",
            s(&socket_dir.join(format!("{stem}.d")).join("backend.sock")),
        ),
        ("CAP", s(&socket.with_extension("cap"))),
        ("LOCK", s(Path::new(&lock))),
    ])
}

/// Stop what `ensure` started in ROOT, which no step of a scenario owns: the process named in each `*.sock.lock`
/// under it, when it still has the start time the lock file recorded (SIGTERM, then SIGKILL after 3 s).
pub fn stop_detached(b: &saman::Blocking, root: &Root) {
    fn locks(b: &saman::Blocking, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(rd) = eitri::fs::read_dir(b, dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() && depth > 0 {
                locks(b, &p, depth - 1, out);
            } else if t.is_file() && p.to_string_lossy().ends_with(".sock.lock") {
                out.push(p);
            }
        }
    }
    let mut files = Vec::new();
    locks(b, root.path(), 4, &mut files);
    for f in files {
        let text = eitri::fs::read_to_string(b, &f).unwrap_or_default();
        let mut it = text.split_whitespace();
        let (Some(pid), Some(start)) = (it.next(), it.next()) else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if crate::exec::start_time(b, pid).as_deref() != Some(start) {
            continue;
        }
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        // each leftover hub gets 3 s to end after SIGTERM, then SIGKILL: its end is the event (its pidfd)
        crate::wait::ends(pid, Some(Duration::from_secs(3)));
        if unsafe { libc::kill(pid as i32, 0) } == 0 {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    }
}

/// Removes the containers a scenario left in ROOT's own podman store (its `XDG_DATA_HOME`): a row that fails before
/// its last step leaves its fixtures running, and once the root is gone no podman can see them, so they keep their
/// host ports and the next rows' fixtures can't bind them.
pub fn remove_containers(b: &saman::Blocking, root: &Root) {
    if !eitri::fs::is_dir(b, root.path().join("xdg-data/containers")) {
        return;
    }
    // best effort: a store with nothing to remove, or no podman, leaves nothing to report
    annall::done(
        Command::new("podman")
            .args(["rm", "--all", "--force", "--time", "0"])
            .env_clear()
            .envs(root.base_env(b, vec![]))
            .status(b),
        "remove a scenario's containers",
    );
}

// ---------------------------------------------------------------- hubs

pub struct Hub {
    pub name: String,
    pub root: Arc<Root>,
    pub env: Env,
    pub child: Child,
    pub pid: u32,
    pub log: PathBuf,
    pub socket: PathBuf,
    exit: Option<std::process::ExitStatus>,
}

/// The variable that names where a hub finds the runner bundle its own runner is installed from.
const BUNDLES_VAR: &str = "DRGNX_RUNNER_BUNDLES";

/// The runner bundle of the hub BIN: the `sleipnir` built beside it (one workspace build, so one commit), linked as
/// `<root>/bundle/<arch>/sleipnir`. A hub that looked in `target/bundle` instead found whatever an earlier run left in a
/// target folder of the build machine: a runner older than the hub, which refused the hub's flags and stayed down
/// (a job placed on the local runner never ran). None when the build has no `sleipnir` beside the hub.
fn own_bundle(b: &saman::Blocking, root: &Path, bin: &Path) -> Option<PathBuf> {
    let sleipnir = eitri::fs::canonicalize(b, bin.parent()?.join("sleipnir")).ok()?;
    let dir = root.join("bundle");
    let arch = dir.join(std::env::consts::ARCH);
    eitri::fs::create_dir_all(b, &arch).ok()?;
    // a second hub of the root (a restart row) finds the link made
    match eitri::fs::symlink(b, &sleipnir, arch.join("sleipnir")) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    Some(dir)
}

pub struct StartSpec<'a> {
    pub name: &'a str,
    pub root: Arc<Root>,
    pub bin: &'a Path,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub parent_pid: u32,
    pub index: usize,
}

impl Hub {
    pub(crate) fn start(b: &saman::Blocking, spec: StartSpec) -> Result<Hub, String> {
        let r = spec.root.path();
        let mut extra = spec.env;
        if !extra.iter().any(|(k, _)| k == BUNDLES_VAR)
            && let Some(dir) = own_bundle(b, r, spec.bin)
        {
            extra.push((BUNDLES_VAR.into(), dir.to_string_lossy().into_owned()));
        }
        let vars = spec.root.base_env(b, extra);
        let env = Env {
            vars: vars.clone(),
            uid: unsafe { libc::geteuid() },
        };
        let log = r.join(format!("{}-{}.log", spec.name, spec.index));
        let out = eitri::open_append(b, &log, Some(0o644))
            .map_err(|e| format!("cannot make the hub's log: {e}"))?;
        let child = Command::new(spec.bin)
            .args([
                "serve",
                "--foreground",
                "--parent-pid",
                &spec.parent_pid.to_string(),
            ])
            .args(&spec.args)
            .env_clear()
            .envs(&vars)
            .current_dir(r)
            .spawn(
                b,
                Io::Null,
                Io::file(std::os::fd::OwnedFd::from(
                    out.try_clone().map_err(|e| e.to_string())?,
                )),
                Io::file(std::os::fd::OwnedFd::from(out)),
            )
            .map_err(|e| format!("cannot start {}: {e}", spec.bin.display()))?;
        let pid = child.id();
        let socket = paths::socket_path(b, &env);
        Ok(Hub {
            name: spec.name.to_string(),
            root: spec.root,
            env,
            child,
            pid,
            log,
            socket,
            exit: None,
        })
    }

    pub fn cap(&self) -> PathBuf {
        self.socket.with_extension("cap")
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root.path().join("state").join("drgnx")
    }

    /// The variables a step can use in its strings (`$PID(name)` and `$HARNESS_PID` are the executor's).
    pub fn vars(&self, b: &saman::Blocking) -> BTreeMap<&'static str, String> {
        layout_vars(b, &self.root, &self.env)
    }

    /// Has the process ended?  (Reaps it.)
    pub fn exited(&mut self) -> Option<std::process::ExitStatus> {
        if self.exit.is_none() {
            self.exit = self.child.try_wait().ok().flatten();
        }
        self.exit
    }

    /// The last lines of the hub's own log (`<state>/hub/log/hub-*.jsonl`), for a failure message.
    pub fn jsonl_tail(&self, b: &saman::Blocking) -> String {
        self.jsonl_tail_n(b, 12)
    }

    /// The newest file of the hub's own log folder, read once the hub's log worker has written what it holds (see
    /// [`read_settled`]).
    fn jsonl_text(&self, b: &saman::Blocking) -> String {
        let dir = self.state_dir().join("hub").join("log");
        let mut files: Vec<PathBuf> = eitri::fs::read_dir(b, dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        files.sort();
        files.last().map(|f| read_settled(b, f)).unwrap_or_default()
    }

    /// The last N lines of the hub's own log.
    pub fn jsonl_tail_n(&self, b: &saman::Blocking, n: usize) -> String {
        let text = self.jsonl_text(b);
        // loro's block diagnostics come by the dozen per export and would push the hub's own lines out
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| !l.contains("\"target\":\"loro_internal"))
            .collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }

    /// The last N warnings and errors of the hub's own log: what a failure needs when the log's tail is all stack dumps.
    pub fn jsonl_problems_n(&self, b: &saman::Blocking, n: usize) -> String {
        let text = self.jsonl_text(b);
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("\"level\":\"WARN\"") || l.contains("\"level\":\"ERROR\""))
            .collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }

    pub fn log_tail(&self, b: &saman::Blocking) -> String {
        self.log_tail_n(b, 15)
    }

    /// The last N lines of what the hub wrote to its stderr and stdout.
    pub fn log_tail_n(&self, b: &saman::Blocking, n: usize) -> String {
        let text = read_settled(b, &self.log);
        let lines: Vec<&str> = text.lines().collect();
        let from = lines.len().saturating_sub(n);
        lines[from..].join("\n")
    }

    /// Wait until `ping` is answered on the socket.
    pub(crate) fn wait_ready(
        &mut self,
        b: &saman::Blocking,
        within: Duration,
    ) -> Result<(), String> {
        let mut deadline = Deadline::new(within, Some(self.pid));
        loop {
            if let Some(status) = self.exited() {
                return Err(format!(
                    "the hub ended with {} before it answered ping; its log:\n{}",
                    describe(status),
                    self.log_tail(b)
                ));
            }
            if ping(b, &self.socket) {
                return Ok(());
            }
            if deadline.left(b).is_zero() {
                return Err(format!(
                    "no ping answer on {} {}; the hub's log:\n{}",
                    self.socket.display(),
                    deadline.ended(within),
                    self.log_tail(b)
                ));
            }
            stund::sleep_blocking(Duration::from_millis(50));
        }
    }

    /// SIGTERM, then SIGKILL after three seconds.
    pub fn terminate(&mut self) {
        if self.exited().is_some() {
            return;
        }
        unsafe { libc::kill(self.pid as i32, libc::SIGTERM) };
        // its end is the event (its pidfd), for at most three seconds
        crate::wait::ends(self.pid, Some(Duration::from_secs(3)));
        if self.exited().is_none() {
            // the hub may have exited just now
            annall::done(self.child.kill(), "end the hub");
            annall::done(self.child.wait(), "reap the hub");
        }
    }
}

/// The text of a hub's log file for a failure excerpt, read again until its size stays the same over one pause (bounded
/// at two seconds). The hub's log lines go through a worker thread of its own, so a hub that is starved (or hung) has
/// lines in its queue that the file does not hold yet: a single read can be shorter than the file will be.
fn read_settled(b: &saman::Blocking, path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut text = eitri::fs::read_to_string(b, path).unwrap_or_default();
    while Instant::now() < deadline {
        // timer: deadline — the quiet period that shows the log is complete (its writer thread has no notice for it)
        stund::sleep_blocking(Duration::from_millis(200));
        let again = eitri::fs::read_to_string(b, path).unwrap_or_default();
        let same = again.len() == text.len();
        text = again;
        if same {
            break;
        }
    }
    text
}

pub fn describe(status: std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(c), _) => format!("exit code {c}"),
        (_, Some(s)) => format!("signal {s}"),
        _ => "an unknown status".into(),
    }
}

/// The folder where the kernel tells of its processes (a test has a stand-in).
const PROC: &str = "/proc";

/// The processes that process PID started and that run now, from the folder PROC. Only Linux says so; elsewhere none.
fn children(b: &saman::Blocking, proc: &Path, pid: u32) -> Vec<u32> {
    let Ok(tasks) = eitri::fs::read_dir(b, proc.join(format!("{pid}/task"))) else {
        return vec![];
    };
    tasks
        .flatten()
        .filter_map(|t| eitri::fs::read_to_string(b, t.path().join("children")).ok())
        .flat_map(|text| {
            text.split_whitespace()
                .filter_map(|pid| pid.parse().ok())
                .collect::<Vec<u32>>()
        })
        .collect()
}

/// The programs that HUB started and that run now (an agent, a tool), and what these started, from the folder PROC. A
/// child that runs the hub's own program is a service of it (or a child that has not become its program yet): it and what
/// it started are not in the list.
fn programs_of(b: &saman::Blocking, proc: &Path, hub: u32) -> Vec<u32> {
    let program = |pid: u32| eitri::fs::read_link(b, proc.join(format!("{pid}/exe"))).ok();
    let own = program(hub);
    let mut next = children(b, proc, hub);
    next.retain(|&pid| own.is_none() || program(pid) != own);
    let mut found: Vec<u32> = vec![];
    while let Some(pid) = next.pop() {
        if !found.contains(&pid) {
            found.push(pid);
            next.extend(children(b, proc, pid));
        }
    }
    found.sort_unstable();
    found
}

/// The programs that the hub of process HUB started and that run now ([`programs_of`]), for a failure that says what each
/// waits on.
pub fn programs(b: &saman::Blocking, hub: u32) -> Vec<u32> {
    programs_of(b, Path::new(PROC), hub)
}

/// Whether any thread of process PID is in uninterruptible sleep (state `D`) now: blocked in the kernel on the disk,
/// as a hub is while its writer waits on a busy disk's checkpoint.  Only Linux says so (the folder PROC); elsewhere no.
fn blocked_on_disk(b: &saman::Blocking, proc: &Path, pid: u32) -> bool {
    let Ok(tasks) = eitri::fs::read_dir(b, proc.join(format!("{pid}/task"))) else {
        return false;
    };
    tasks.flatten().any(|t| {
        eitri::fs::read_to_string(b, t.path().join("stat")).is_ok_and(|s| {
            // `pid (comm) S ...`: the state follows the last `)`, the name may hold one
            s.rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('D'))
        })
    })
}

/// The time a thread has spent ready to run and not run, from its `schedstat` (`CPU_NS RUN_DELAY_NS SLICES`).
fn parse_run_delay(text: &str) -> Option<u64> {
    text.split_whitespace().nth(1)?.parse().ok()
}

/// Each thread's total run-queue delay (ns) of process PID now, by thread id: what a loaded host kept from a hub that
/// wanted to run. Empty where the folder PROC does not say (not Linux, or the process is gone).
fn run_delays(b: &saman::Blocking, proc: &Path, pid: u32) -> BTreeMap<u32, u64> {
    let Ok(tasks) = eitri::fs::read_dir(b, proc.join(format!("{pid}/task"))) else {
        return BTreeMap::new();
    };
    tasks
        .flatten()
        .filter_map(|t| {
            let tid = t.file_name().to_str()?.parse().ok()?;
            let text = eitri::fs::read_to_string(b, t.path().join("schedstat")).ok()?;
            Some((tid, parse_run_delay(&text)?))
        })
        .collect()
}

/// How long the busiest thread of the hub was kept from running between two looks: the largest increase of one thread's
/// run-queue delay (a thread that is new counts from its start). One thread, not the sum: many threads that each wait a
/// little do not add up to a stretch longer than the one that passed.
fn starved_since(before: &BTreeMap<u32, u64>, now: &BTreeMap<u32, u64>) -> Duration {
    let most = now
        .iter()
        .map(|(tid, delay)| delay.saturating_sub(before.get(tid).copied().unwrap_or(0)))
        .max()
        .unwrap_or(0);
    Duration::from_nanos(most)
}

/// The processes a wait depends on, once each and in the order given: the HUB (when there is one) and then the OTHERS (a
/// bridge or helper that a connection talks to, a child the row spawned). The one rule for the set; the window of every
/// wait is the own time of all of them, because a wait that looks at the hub alone charges the time that the host kept
/// a bridge, or a child it waits for, from running (gate c26b, 2026-12-18: load average 59, a bridge that had just
/// started was charged 5 s in which the hub was idle).
pub fn watched(hub: Option<u32>, others: impl IntoIterator<Item = Option<u32>>) -> Vec<u32> {
    let mut set: Vec<u32> = Vec::new();
    for pid in hub.into_iter().chain(others.into_iter().flatten()) {
        if !set.contains(&pid) {
            set.push(pid);
        }
    }
    set
}

/// How often a wait looks at what the hub is doing.
pub const SLICE: Duration = Duration::from_millis(100);

/// A wait's deadline that does not run while the hub is blocked on the disk, nor while the host did not run this
/// process.  A hub on a loaded machine answers late because the disk made it wait, not because it hangs or is slow in
/// its own work; that time is not charged, for [`DISK_WINDOWS`] windows at most (a hub that stays on its disk longer is
/// charged, so the limit still ends it), and the limit still ends a hub that has stopped answering while it is idle or
/// running.  A host that freezes the whole run (a paused VM) spends one step of the window per look, not the freeze
/// ([`stund::Budget`]); a wait the host never runs ends at six windows and says so ([`Deadline::ended`]).
pub struct Deadline {
    budget: stund::Budget,
    /// The processes the wait depends on: the hub, and the helper or the children that the row waits for. The one set
    /// that a wait's window is the own time of (thread ids are machine-wide, so one map of delays serves all of them).
    pids: Vec<u32>,
    /// The hub whose programs the wait depends on too ([`Deadline::of_hub`]). They are read at each look: an agent starts
    /// and ends while the wait goes on.
    hub: Option<u32>,
    /// The folder where the kernel tells of its processes: [`PROC`], or a test's stand-in.
    proc: PathBuf,
    /// The watched threads' run-queue delays at the last look.
    delays: BTreeMap<u32, u64>,
    /// The time of the last look, and what the window did not charge so far: the hub waited on its disk, or was kept
    /// from running. A failure names both (the window is the hub's own time; the machine's part is said, not hidden).
    last: Option<stund::real::Instant>,
    on_disk: Duration,
    /// The part of `on_disk` in which only a program that the hub started waited on its disk, not the hub.
    program_on_disk: Duration,
    not_run: Duration,
    /// The most disk time the window does not charge: [`DISK_WINDOWS`] windows.
    disk_cap: Duration,
    /// When the row's waits end in real time, whatever a window did not charge ([`row_waits_until`]).
    row_end: Option<stund::real::Instant>,
    /// The row's end, and not the window, ended this wait.
    cut: bool,
}

thread_local! {
    static ROW_END: std::cell::Cell<Option<stund::real::Instant>> = const { std::cell::Cell::new(None) };
    /// A test's hold on the row's clock ([`row_ends_when`]).
    #[cfg(test)]
    static ROW_HELD: std::cell::Cell<Option<&'static dyn Fn() -> bool>> = const { std::cell::Cell::new(None) };
}

/// The waits of the row that this thread runs end at END, shortly before the row's bound: the run's watchdog ends a row at
/// its bound with no word of what it waited for, so a wait that fails before it can still ask the hub.
pub fn row_waits_until(end: stund::real::Instant) {
    ROW_END.with(|e| e.set(Some(end)));
    #[cfg(test)]
    ROW_HELD.set(None);
}

/// A test holds the row's clock: the row's time is also over once OVER says so (an event of the row's own steps), until
/// [`row_waits_until`] sets an end again. OVER is kept for the test process's life.
#[cfg(test)]
pub fn row_ends_when(over: impl Fn() -> bool + 'static) {
    ROW_HELD.set(Some(Box::leak(Box::new(over))));
}

fn held_over() -> bool {
    #[cfg(test)]
    return ROW_HELD.get().is_some_and(|over| over());
    #[cfg(not(test))]
    false
}

/// Whether the time of the row that this thread runs is over. The one clock of a row: its waits end by it, and it says
/// whether another step or repeat starts.
pub fn row_is_over() -> bool {
    held_over()
        || ROW_END
            .with(std::cell::Cell::get)
            .is_some_and(|end| stund::real::instant() >= end)
}

/// How many windows of a hub's disk time a wait does not charge. Past them the disk time is charged: a thread of the hub
/// that stays in `D` (c51-all2: a 30 s wait ran 3 min, until the stage's guard stopped the shard) ends the wait with a
/// failure that names the disk, never a hang.
pub const DISK_WINDOWS: u32 = 2;

impl Deadline {
    pub fn new(within: Duration, pid: Option<u32>) -> Deadline {
        Deadline {
            budget: stund::Budget::new(within, SLICE),
            pids: pid.into_iter().collect(),
            hub: None,
            proc: PROC.into(),
            delays: BTreeMap::new(),
            last: None,
            on_disk: Duration::ZERO,
            program_on_disk: Duration::ZERO,
            not_run: Duration::ZERO,
            disk_cap: within * DISK_WINDOWS,
            row_end: ROW_END.with(std::cell::Cell::get),
            cut: false,
        }
    }

    /// The time left at NOW: the stretch since the last look is not charged when the hub was BLOCKED on the disk (while
    /// its disk time is under the cap), nor the CREDIT of it: the time the hub wanted to run and the host did not let it
    /// ([`starved_since`]).
    fn left_credited(
        &mut self,
        now: stund::real::Instant,
        blocked: bool,
        credit: Duration,
    ) -> Duration {
        let excused = blocked && self.on_disk < self.disk_cap;
        // one look never gives back more than a slice of disk time: a freeze of the host is the budget's own rule
        if let Some(last) = self.last.replace(now)
            && excused
        {
            self.on_disk += now.saturating_duration_since(last).min(SLICE);
        }
        self.not_run += credit;
        let left = self.budget.look_credited(now, !excused, credit);
        if held_over() {
            self.cut = !left.is_zero();
            return Duration::ZERO;
        }
        let Some(end) = self.row_end else {
            return left;
        };
        let of_row = end.saturating_duration_since(now);
        self.cut = of_row.is_zero() && !left.is_zero();
        left.min(of_row)
    }

    /// A window that is the own time of every process of PIDS (see [`watched`]).
    pub fn watching(within: Duration, pids: Vec<u32>) -> Deadline {
        let mut d = Deadline::new(within, None);
        d.pids = pids;
        d
    }

    /// The window is the own time of the programs that HUB started too (none: no hub): a hub that answers a start with what
    /// its agent said is idle while the agent's process waits on its disk (2026-12-29: a disk that stood still for 5 s was
    /// charged to a hub that had done its part of `agents/start` in 7 ms).
    pub fn of_hub(mut self, hub: Option<u32>) -> Deadline {
        self.hub = hub;
        self
    }

    /// The processes the window is the own time of (read by the tests of the set).
    #[cfg(test)]
    pub fn pids(&self) -> &[u32] {
        &self.pids
    }

    /// The time left now (zero: the wait is over), looking at the watched processes: one blocked on its disk, or kept
    /// from running.
    pub fn left(&mut self, b: &saman::Blocking) -> Duration {
        self.left_looked(b, stund::real::instant())
    }

    /// [`Deadline::left`] at NOW.
    fn left_looked(&mut self, b: &saman::Blocking, now: stund::real::Instant) -> Duration {
        let programs = self
            .hub
            .map(|hub| programs_of(b, &self.proc, hub))
            .unwrap_or_default();
        let on_disk = |pids: &[u32]| pids.iter().any(|&pid| blocked_on_disk(b, &self.proc, pid));
        let own = on_disk(&self.pids);
        let blocked = own || on_disk(&programs);
        let pids = watched(None, self.pids.iter().chain(&programs).copied().map(Some));
        let delays = (!pids.is_empty()).then(|| {
            pids.iter()
                .flat_map(|&pid| run_delays(b, &self.proc, pid))
                .collect::<BTreeMap<_, _>>()
        });
        let before = self.on_disk;
        let left = self.left_seen(now, blocked, delays);
        if !own {
            self.program_on_disk += self.on_disk - before;
        }
        left
    }

    /// [`Deadline::left`] with what the hub showed at NOW: BLOCKED on its disk, and its threads' run-queue DELAYS (none:
    /// no hub to look at). The first look of a hub only takes the baseline: a thread's delay since its start is no
    /// stretch of this wait.
    fn left_seen(
        &mut self,
        now: stund::real::Instant,
        blocked: bool,
        delays: Option<BTreeMap<u32, u64>>,
    ) -> Duration {
        let credit = match delays {
            Some(now_delays) => {
                let credit = if self.delays.is_empty() {
                    Duration::ZERO
                } else {
                    starved_since(&self.delays, &now_delays)
                };
                self.delays = now_delays;
                credit
            }
            None => Duration::ZERO,
        };
        self.left_credited(now, blocked, credit)
    }

    /// Why the wait ended, for its failure text: `within N ms`, or that the host did not run the wait.
    pub fn ended(&self, within: Duration) -> String {
        let said = match self.budget.over() {
            Some(stund::Over::HostStalled { wall }) => format!(
                "because the host did not run the wait for {} s",
                wall.as_secs()
            ),
            _ if self.cut => "before the row's bound".to_string(),
            _ => format!("within {} ms", within.as_millis()),
        };
        // the machine's part of the wait: the window counts the hub's own time, and the failure says how much was not
        match (self.on_disk.is_zero(), self.not_run.is_zero()) {
            (true, true) => said,
            _ => {
                let program = if self.program_on_disk.is_zero() {
                    String::new()
                } else {
                    format!(
                        "{} ms a program that it started waited on its disk, ",
                        self.program_on_disk.as_millis()
                    )
                };
                format!(
                    "{said} of the hub's own time (not counted: {} ms the hub waited on its disk, {program}{} ms the host kept it from running)",
                    self.on_disk
                        .saturating_sub(self.program_on_disk)
                        .as_millis(),
                    self.not_run.as_millis()
                )
            }
        }
    }
}

/// Does a hub answer `ping` here?  (On a v1 hub the first line is its challenge: lines are read until the answer.)
pub fn ping(b: &saman::Blocking, socket: &Path) -> bool {
    let Ok(mut s) = eitri::socket::connect_unix(b, socket) else {
        return false;
    };
    annall::done(
        s.set_read_timeout(Some(Duration::from_millis(500))),
        "set a read timeout",
    );
    if s.write_all(b"{\"id\":0,\"method\":\"ping\"}\n").is_err() {
        return false;
    }
    let mut r = BufReader::new(s);
    for _ in 0..4 {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return false;
        }
        if serde_json::from_str::<Value>(&line)
            .is_ok_and(|v| v["id"] == 0 && v.get("result").is_some())
        {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------- connections

enum Msg {
    Line(String),
    Eof,
}

pub struct Conn {
    writer: Box<dyn Write + Send>,
    /// The socket itself, for `close_write` (none for the other uid's relay, whose stdin is closed instead).
    socket: Option<UnixStream>,
    rx: Receiver<Msg>,
    /// While set (the `pause` step), the reader stops reading the socket: a client that stopped reading.  A step
    /// that reads clears it.
    pause: Arc<Pause>,
    /// Lines read but not yet consumed by an `expect` (earlier non-matching lines stay here).
    buf: VecDeque<String>,
    eof: bool,
    helper: Option<Child>,
    /// The hub's challenge nonce, once read.
    hub_nonce: Option<String>,
    /// The hub this connection is to: an `expect` does not charge the time that hub is blocked on the disk ([`Deadline`]).
    pub hub_pid: Option<u32>,
    pub next_id: u64,
}

/// A flag that a reader thread waits on while it is held: the reader goes on the moment it is lifted (a condition
/// variable, no look on a clock).
#[derive(Default)]
struct Pause {
    held: Mutex<bool>,
    lifted: Condvar,
}

impl Pause {
    fn hold(&self) {
        *saman::lock(&self.held) = true;
    }

    fn lift(&self) {
        *saman::lock(&self.held) = false;
        self.lifted.notify_all();
    }

    /// Return when the flag is not held (at once when it is not).
    fn pass(&self) {
        let held = saman::lock(&self.held);
        drop(
            self.lifted
                .wait_while(held, |h| *h)
                .unwrap_or_else(|e| e.into_inner()),
        );
    }
}

fn spawn_reader(r: impl Read + Send + 'static, pause: Arc<Pause>) -> Receiver<Msg> {
    let (tx, rx) = channel();
    // detached: it ends at the connection's end
    saman::spawn_thread("domr-reader", move |_b| {
        let mut r = BufReader::new(r);
        let mut raw = Vec::new();
        loop {
            pause.pass();
            raw.clear();
            match r.read_until(b'\n', &mut raw) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    while matches!(raw.last(), Some(b'\n' | b'\r')) {
                        raw.pop();
                    }
                    if tx
                        .send(Msg::Line(String::from_utf8_lossy(&raw).into_owned()))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
        saman::delivered(tx.send(Msg::Eof), "the reader's end");
    })
    .expect("the reader thread starts");
    rx
}

/// A connect to PATH, given up after WITHIN. A listener whose accept queue is full holds a connect with no bound of its
/// own, so it has a thread: one that is given up ends when that listener closes.
fn connect_within(
    b: &saman::Blocking,
    path: &Path,
    within: Duration,
) -> std::io::Result<UnixStream> {
    let (tx, rx) = channel();
    let path = path.to_path_buf();
    saman::spawn_thread("domr-connect", move |b| {
        saman::delivered(tx.send(eitri::socket::connect_unix(b, &path)), "a connect")
    })
    .map_err(|e| std::io::Error::other(e.to_string()))?;
    // timer: deadline — the row's end: a connect into a full queue sends no event
    saman::recv_timeout(b, &rx, within).map_err(std::io::Error::other)?
}

fn as_json(line: &str) -> Value {
    serde_json::from_str(line).unwrap_or_else(|_| Value::String(line.to_string()))
}

impl Conn {
    /// Stop reading the socket (what arrives stays in the socket's buffer) until a step reads again.
    pub fn pause(&self) {
        self.pause.hold();
    }

    /// Connect to a Unix socket, retrying for up to `retry` (agent sockets appear a moment after the hub). The row's end
    /// ([`row_waits_until`]) cuts the retry and each connect, as it cuts every wait of the row.
    pub(crate) fn open(b: &saman::Blocking, path: &Path, retry: Duration) -> Result<Conn, String> {
        let begun = Instant::now();
        let end = ROW_END.with(std::cell::Cell::get);
        let of_row = |most: Duration| {
            end.map_or(most, |end| {
                most.min(end.saturating_duration_since(stund::real::instant()))
            })
        };
        let stream = loop {
            // the folder's word ends each wait: its watch is made before the try, so a bind in between is never missed
            let folder = crate::exec::watch_near(b, path)?;
            // a connect waits for as long as the listener's queue is full: it has the row's time, not the retry's
            let within = end.map_or(retry, |_| of_row(Duration::MAX));
            match connect_within(b, path, within.max(SLICE)) {
                Ok(s) => break s,
                Err(e) => {
                    let left = of_row(retry.saturating_sub(begun.elapsed()));
                    if left.is_zero() {
                        return Err(format!("cannot connect to {}: {e}", path.display()));
                    }
                    folder.word(b, Some(left));
                }
            }
        };
        Self::from_stream(stream)
    }

    /// A connection over STREAM, which another process opened (a runner link the hub dialled to this harness).
    pub(crate) fn from_stream(stream: UnixStream) -> Result<Conn, String> {
        annall::done(
            stream.set_write_timeout(Some(Duration::from_secs(10))),
            "set a write timeout",
        );
        let reader = stream.try_clone().map_err(|e| e.to_string())?;
        let socket = stream.try_clone().map_err(|e| e.to_string())?;
        let pause = Arc::new(Pause::default());
        Ok(Conn {
            writer: Box::new(stream),
            socket: Some(socket),
            rx: spawn_reader(reader, pause.clone()),
            pause,
            buf: VecDeque::new(),
            eof: false,
            helper: None,
            hub_nonce: None,
            hub_pid: None,
            next_id: 1,
        })
    }

    /// Connect as another uid: `connect-as` of this program, run as `nobody` (setpriv as root, else `sudo -n -u nobody`),
    /// relays the connection over its stdio.  The program is copied into `dir` first, which must be reachable by that uid.
    pub(crate) fn open_as_other_uid(
        b: &saman::Blocking,
        path: &Path,
        dir: &Path,
    ) -> Result<Conn, String> {
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        let copy = dir.join("connect-as");
        // run at once: copied through hlaup, never held open for writing by another thread's fork
        hlaup::copy(b, &me, &copy)
            .map_err(|e| format!("cannot copy the harness for connect-as: {e}"))?;
        eitri::fs::set_permissions(b, &copy, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        eitri::fs::set_permissions(b, dir, std::fs::Permissions::from_mode(0o711))
            .map_err(|e| e.to_string())?;
        // setpriv is util-linux's (Fedora's util-linux-core has none): without it root goes through sudo too
        let setpriv = Command::new("setpriv")
            .arg("--version")
            .status(b)
            .is_ok_and(|s| s.success());
        let mut cmd = if unsafe { libc::geteuid() } == 0 && setpriv {
            let mut c = Command::new("setpriv");
            c.args(["--reuid", "65534", "--regid", "65534", "--clear-groups"]);
            c
        } else {
            let mut c = Command::new(stig::var("SUDO").unwrap_or_else(|| "sudo".into()));
            c.args(["-n", "-u", "nobody"]);
            c
        };
        let mut child = cmd
            .arg(&copy)
            .args(["connect-as", "--socket"])
            .arg(path)
            .spawn(b, Io::Pipe, Io::Pipe, Io::Inherit)
            .map_err(|e| format!("cannot start connect-as: {e}"))?;
        let writer = child.stdin.take().expect("piped");
        let reader = child.stdout.take().expect("piped");
        Ok(Conn {
            writer: Box::new(writer),
            socket: None,
            rx: spawn_reader(reader, Arc::new(Pause::default())),
            pause: Arc::new(Pause::default()),
            buf: VecDeque::new(),
            eof: false,
            helper: Some(child),
            hub_nonce: None,
            hub_pid: None,
            next_id: 1,
        })
    }

    /// A child's stdin and stdout as a connection (both piped).  It is killed when the connection is dropped.
    pub(crate) fn from_child(mut child: Child) -> Result<Conn, String> {
        let writer = child.stdin.take().ok_or("the child has no piped stdin")?;
        let reader = child.stdout.take().ok_or("the child has no piped stdout")?;
        Ok(Conn {
            writer: Box::new(writer),
            socket: None,
            rx: spawn_reader(reader, Arc::new(Pause::default())),
            pause: Arc::new(Pause::default()),
            buf: VecDeque::new(),
            eof: false,
            helper: Some(child),
            hub_nonce: None,
            hub_pid: None,
            next_id: 1,
        })
    }

    /// The window of a wait on this connection: the own time of the hub it works with, of the programs that the hub
    /// started, and of the child it talks to.
    pub(crate) fn deadline(&self, within: Duration) -> Deadline {
        Deadline::watching(within, watched(self.hub_pid, [self.child_pid()])).of_hub(self.hub_pid)
    }

    /// The pid of the child this connection talks to (none: a socket's connection).
    pub(crate) fn child_pid(&self) -> Option<u32> {
        self.helper.as_ref().map(Child::id)
    }

    /// The child's exit status, waiting up to `within` (an error when the connection is not a child's or it runs on).
    pub(crate) fn wait_exit(
        &mut self,
        b: &saman::Blocking,
        within: Duration,
    ) -> Result<std::process::ExitStatus, String> {
        let child = self
            .helper
            .as_mut()
            .ok_or("the connection is not a child process")?;
        // the window is the child's own time, as a hub's is: what the host's disk or run queue kept from it is not
        // charged (a bridge that gave up still read as running after 3 s on a machine of load 17: c24b, 2026-12-18)
        let mut deadline = Deadline::new(within, Some(child.id()));
        loop {
            if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                return Ok(s);
            }
            if deadline.left(b).is_zero() {
                return Err(format!(
                    "the child is still running {}",
                    deadline.ended(within).replace("within", "after")
                ));
            }
            // the child's end is the event (its pidfd); the slice only asks the window's budget again
            crate::wait::ends(child.id(), Some(SLICE));
        }
    }

    /// Write one line.  A hub that closed the connection meanwhile is not an error here: the next `expect_closed` says so.
    pub(crate) fn send_line(&mut self, text: &str, newline: bool) -> Result<(), String> {
        let mut data = text.as_bytes().to_vec();
        if newline {
            data.push(b'\n');
        }
        self.send_bytes(&data)
    }

    pub(crate) fn send_bytes(&mut self, data: &[u8]) -> Result<(), String> {
        match self
            .writer
            .write_all(data)
            .and_then(|()| self.writer.flush())
        {
            Ok(()) => Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(format!("write failed: {e}")),
        }
    }

    /// End what this side sends (the hub reads EOF; the connection still reads): a client that vanished mid-line.
    pub(crate) fn close_write(&mut self) -> Result<(), String> {
        match &self.socket {
            Some(s) => s
                .shutdown(std::net::Shutdown::Write)
                .map_err(|e| format!("shutdown failed: {e}")),
            None => {
                // the relay's stdin closed: it shuts its socket's write side
                self.writer = Box::new(std::io::sink());
                Ok(())
            }
        }
    }

    fn pull(
        &mut self,
        b: &saman::Blocking,
        wait: Duration,
    ) -> Result<Option<String>, RecvTimeoutError> {
        if let Some(l) = self.buf.pop_front() {
            return Ok(Some(l));
        }
        self.fetch(b, wait)
    }

    /// The next line from the wire; `Ok(None)` at EOF.
    fn fetch(
        &mut self,
        b: &saman::Blocking,
        wait: Duration,
    ) -> Result<Option<String>, RecvTimeoutError> {
        if self.eof {
            return Ok(None);
        }
        self.pause.lift();
        match saman::recv_timeout(b, &self.rx, wait)? {
            Msg::Line(l) => Ok(Some(l)),
            Msg::Eof => {
                self.eof = true;
                Ok(None)
            }
        }
    }

    fn recent(&self, seen: &[String]) -> String {
        if seen.is_empty() {
            "nothing arrived".into()
        } else {
            format!("lines seen: {}", seen.join(" | "))
        }
    }

    /// The first buffered or arriving line that matches; earlier non-matching lines stay buffered.
    pub(crate) fn expect(
        &mut self,
        b: &saman::Blocking,
        pattern: &Value,
        within: Duration,
        caps: &mut Captures,
    ) -> Result<Value, String> {
        let mut why = String::new();
        let mut i = 0;
        while i < self.buf.len() {
            let v = as_json(&self.buf[i]);
            let mut trial = caps.clone();
            match matcher::matches(pattern, &v, &mut trial) {
                Ok(()) => {
                    self.buf.remove(i);
                    *caps = trial;
                    return Ok(v);
                }
                Err(e) => why = e,
            }
            i += 1;
        }
        let mut deadline = self.deadline(within);
        let mut seen: Vec<String> = Vec::new();
        loop {
            let left = deadline.left(b);
            // in slices, so the hub is looked at while the line is awaited
            match self.fetch(b, left.min(SLICE)) {
                Err(RecvTimeoutError::Timeout) if !left.is_zero() => continue,
                Ok(Some(line)) => {
                    let v = as_json(&line);
                    let mut trial = caps.clone();
                    match matcher::matches(pattern, &v, &mut trial) {
                        Ok(()) => {
                            *caps = trial;
                            return Ok(v);
                        }
                        Err(e) => why = e,
                    }
                    seen.push(line.clone());
                    self.buf.push_back(line);
                }
                Ok(None) => {
                    return Err(format!(
                        "the connection closed before a line matched {pattern} ({why}); {}",
                        self.recent(&seen)
                    ));
                }
                Err(_) => {
                    let buffered: Vec<String> = self.buf.iter().cloned().collect();
                    return Err(format!(
                        "no line matched {pattern} {} ({why}); {}",
                        deadline.ended(within),
                        self.recent(&buffered)
                    ));
                }
            }
        }
    }

    /// The answer to the `config/settings` request ID: the overrides it holds for the user (`pending`: trust keys)
    /// are allowed at once with `config/settings-confirm`, and the answer then reads as if they had applied
    /// (`applied` is REQUESTED, the overrides the call sent, no `pending`). The lines that arrive meanwhile stay
    /// buffered for the next `expect`.
    pub(crate) fn settle_pending(
        &mut self,
        b: &saman::Blocking,
        id: i64,
        requested: i64,
        within: Duration,
    ) -> Result<(), String> {
        let mut held = Vec::new();
        let mut reply = self.answer(b, id, within, &mut held)?;
        let pending = reply
            .pointer("/result/pending")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut allowed = 0;
        for (k, p) in pending.iter().enumerate() {
            let confirm = 9_000_000 + k as i64;
            let request = serde_json::json!({"id": confirm, "method": "config/settings-confirm",
                "params": {"id": p["id"], "allow": true}});
            self.send_line(&request.to_string(), true)?;
            let answer = self.answer(b, confirm, within, &mut held)?;
            if answer.pointer("/result/applied") != Some(&Value::Bool(true)) {
                return Err(format!("the confirm of {p} was not applied: {answer}"));
            }
            allowed += 1;
        }
        if allowed > 0 {
            reply["result"]["applied"] = requested.into();
            if let Some(r) = reply["result"].as_object_mut() {
                r.remove("pending");
            }
        }
        self.buf.extend(held);
        self.buf.push_back(reply.to_string());
        Ok(())
    }

    /// The reply (a result or an error) to the request ID; the lines before it go to HELD.
    fn answer(
        &mut self,
        b: &saman::Blocking,
        id: i64,
        within: Duration,
        held: &mut Vec<String>,
    ) -> Result<Value, String> {
        let mut deadline = self.deadline(within);
        loop {
            let left = deadline.left(b);
            match self.fetch(b, left.min(SLICE)) {
                Err(RecvTimeoutError::Timeout) if !left.is_zero() => continue,
                Ok(Some(line)) => {
                    let v = as_json(&line);
                    let reply = v.get("result").is_some() || v.get("error").is_some();
                    if reply && v.get("id").and_then(Value::as_i64) == Some(id) {
                        return Ok(v);
                    }
                    held.push(line);
                }
                Ok(None) => return Err(format!("the connection closed before the answer to {id}")),
                Err(_) => {
                    return Err(format!("no answer to {id} {}", deadline.ended(within)));
                }
            }
        }
    }

    /// Every pattern of WANTS must match an entry of the `agent-entries` events of session ID, gathered over as many
    /// events as the hub sends: how many events carry the entries is the hub's timing, not the claim. The events of
    /// ID are taken off the connection; the other lines stay buffered, in order.
    pub(crate) fn expect_entries(
        &mut self,
        b: &saman::Blocking,
        id: &str,
        wants: &[Value],
        within: Duration,
        caps: &mut Captures,
    ) -> Result<(), String> {
        let mut entries: Vec<Value> = Vec::new();
        let take = |line: &str, entries: &mut Vec<Value>| -> bool {
            let v = as_json(line);
            if v["event"] != "agent-entries" || v["data"]["id"].as_str() != Some(id) {
                return false;
            }
            entries.extend(v["data"]["entries"].as_array().cloned().unwrap_or_default());
            true
        };
        let held: Vec<String> = std::mem::take(&mut self.buf).into();
        self.buf = held
            .into_iter()
            .filter(|l| !take(l, &mut entries))
            .collect();
        let missing = |entries: &[Value], caps: &mut Captures| -> Option<Value> {
            let mut trial = caps.clone();
            for w in wants {
                let found = entries.iter().any(|e| {
                    let mut t = trial.clone();
                    // an entry is `[index, {…}]`; a pattern names the entry, or the pair
                    let hit = matcher::matches(w, e, &mut t).is_ok()
                        || e.get(1)
                            .is_some_and(|x| matcher::matches(w, x, &mut t).is_ok());
                    if hit {
                        trial = t;
                    }
                    hit
                });
                if !found {
                    return Some(w.clone());
                }
            }
            *caps = trial;
            None
        };
        let mut deadline = self.deadline(within);
        loop {
            let Some(w) = missing(&entries, caps) else {
                return Ok(());
            };
            let left = deadline.left(b);
            match self.fetch(b, left.min(SLICE)) {
                Err(RecvTimeoutError::Timeout) if !left.is_zero() => continue,
                Ok(Some(line)) => {
                    if !take(&line, &mut entries) {
                        self.buf.push_back(line);
                    }
                }
                Ok(None) => {
                    return Err(format!(
                        "the connection closed before the entries of {id} held {w}; entries seen: {}",
                        Value::Array(entries)
                    ));
                }
                Err(_) => {
                    return Err(format!(
                        "the entries of {id} did not hold {w} {}; entries seen: {}",
                        deadline.ended(within),
                        Value::Array(entries)
                    ));
                }
            }
        }
    }

    /// The very next line must match. PAST: a line of this pattern can come at any time (a link's `ping`), so it is taken
    /// off the connection and the line after it counts; all of it within WITHIN.
    pub(crate) fn expect_next(
        &mut self,
        b: &saman::Blocking,
        pattern: &Value,
        past: Option<&Value>,
        within: Duration,
        caps: &mut Captures,
    ) -> Result<Value, String> {
        let deadline = Instant::now() + within;
        let next = loop {
            let next = self.pull(b, deadline.saturating_duration_since(Instant::now()));
            let passed = past.is_some_and(|p| {
                matches!(&next, Ok(Some(line)) if matcher::matches(p, &as_json(line), &mut caps.clone()).is_ok())
            });
            if !passed {
                break next;
            }
        };
        match next {
            Ok(Some(line)) => {
                let v = as_json(&line);
                matcher::matches(pattern, &v, caps)
                    .map(|()| v)
                    .map_err(|e| format!("the next line {line} does not match {pattern}: {e}"))
            }
            Ok(None) => Err(format!(
                "the connection closed; wanted a line matching {pattern}"
            )),
            Err(_) => Err(format!(
                "no line within {} ms; wanted one matching {pattern}",
                within.as_millis()
            )),
        }
    }

    /// The connection is closed within WITHIN; SILENT: with no line before (a refusal answers nothing).
    pub(crate) fn expect_closed(
        &mut self,
        b: &saman::Blocking,
        within: Duration,
        silent: bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + within;
        loop {
            match self.fetch(b, deadline.saturating_duration_since(Instant::now())) {
                Ok(None) => return Ok(()),
                Ok(Some(line)) if silent => {
                    return Err(format!("a line arrived before the close: {line}"));
                }
                Ok(Some(line)) => self.buf.push_back(line),
                Err(_) => {
                    return Err(format!(
                        "the hub did not close the connection within {} ms",
                        within.as_millis()
                    ));
                }
            }
        }
    }

    /// Every line that is buffered or arrives in the next FOR (a quiet connection ends early only at the deadline).
    pub fn drain_for(&mut self, b: &saman::Blocking, window: Duration) -> Vec<String> {
        let mut lines: Vec<String> = self.buf.drain(..).collect();
        let end = Instant::now() + window;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.fetch(b, left) {
                Ok(Some(l)) => lines.push(l),
                _ => break,
            }
        }
        lines
    }

    /// A hub on its test clock: move it MS (`__test_advance`) and take the answer within WITHIN, which comes once the
    /// tasks the advance woke have settled.
    pub(crate) fn advance(
        &mut self,
        b: &saman::Blocking,
        ms: u64,
        within: Duration,
    ) -> Result<(), String> {
        let req =
            serde_json::json!({"id": "advance", "method": "__test_advance", "params": {"ms": ms}});
        self.send_bytes(format!("{req}\n").as_bytes())?;
        let want = serde_json::json!({"id": "advance", "result": {"now_ms": "$number"}});
        self.expect(b, &want, within, &mut Captures::default())
            .map(drop)
    }

    pub(crate) fn expect_silent(
        &mut self,
        b: &saman::Blocking,
        quiet: Duration,
    ) -> Result<(), String> {
        match self.fetch(b, quiet) {
            Err(_) => Ok(()),
            Ok(Some(line)) => {
                self.buf.push_back(line.clone());
                Err(format!(
                    "a line arrived within {} ms: {line}",
                    quiet.as_millis()
                ))
            }
            Ok(None) => Err("the connection closed (expected silence)".into()),
        }
    }

    /// Wait for the `challenge` event and return the hub's nonce (earlier lines stay buffered).  A connection is
    /// challenged once: a second hello on it uses the nonce the first one read.
    pub(crate) fn challenge(
        &mut self,
        b: &saman::Blocking,
        within: Duration,
    ) -> Result<String, String> {
        if let Some(n) = &self.hub_nonce {
            return Ok(n.clone());
        }
        let mut caps = Captures::default();
        let v = self.expect(
            b,
            &serde_json::json!({"event": "challenge", "data": {"nonce": "$capture:n"}}),
            within,
            &mut caps,
        )?;
        let n = v["data"]["nonce"].as_str().unwrap_or_default().to_string();
        self.hub_nonce = Some(n.clone());
        Ok(n)
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        // the reader thread holds a copy of the socket and ends only at the hub's next line to it: without this, a
        // connection that a step replaced (`connect` with a name in use) stays open at the hub until then, and a
        // scenario that means "this client went away" runs before the hub knows it
        if let Some(s) = &self.socket {
            annall::done(
                s.shutdown(std::net::Shutdown::Both),
                "close a connection that a step ended",
            );
        }
        if let Some(mut c) = self.helper.take() {
            // the helper may have exited already
            annall::done(c.kill(), "end a connection's helper");
            annall::done(c.wait(), "reap a connection's helper");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A look with no credit: the disk alone.
    trait LeftAt {
        fn left_at(&mut self, now: stund::real::Instant, blocked: bool) -> Duration;
    }

    impl LeftAt for Deadline {
        fn left_at(&mut self, now: stund::real::Instant, blocked: bool) -> Duration {
            self.left_credited(now, blocked, Duration::ZERO)
        }
    }

    /// The time that D's window begins at. D read the clock when it was made, and a loaded machine may run the test some
    /// milliseconds later: a first look that charges nothing takes that stretch out, so every value after it is exact.
    fn begins(d: &mut Deadline) -> stund::real::Instant {
        let at = stund::real::instant();
        d.left_at(at, true);
        at
    }

    /// A connection that a step ends is closed at once for the hub, though its reader thread still holds the socket.
    #[test]
    fn a_dropped_connection_is_closed_for_its_peer_at_once() {
        use std::io::Read;
        let (ours, mut hub) = std::os::unix::net::UnixStream::pair().unwrap();
        // the failure of this test is the read that finds no end
        hub.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let conn = Conn::from_stream(ours).unwrap();
        drop(conn);
        let mut rest = Vec::new();
        let got = hub.read_to_end(&mut rest);
        assert!(
            got.is_ok(),
            "the peer sees no end of the connection: {got:?}"
        );
    }

    #[test]
    fn a_deadline_does_not_run_while_the_hub_is_blocked_on_the_disk() {
        let mut d = Deadline::new(Duration::from_secs(5), None);
        let ms = Duration::from_millis;
        let mut at = begins(&mut d);
        // looks every 100 ms (a slice) with the hub free: charged
        for _ in 0..30 {
            at += ms(100);
            d.left_at(at, false);
        }
        assert_eq!(d.left_at(at + ms(100), false), ms(1900));
        at += ms(100);
        // 4 s with the hub blocked (in slices): not charged, the 1.9 s are still left
        for _ in 0..40 {
            at += ms(100);
            assert_eq!(d.left_at(at, true), ms(1900));
        }
        // 1.9 s more with the hub free: over
        for _ in 0..19 {
            at += ms(100);
            d.left_at(at, false);
        }
        assert!(d.left_at(at + ms(100), false).is_zero());
    }

    /// A freeze of the host (a paused VM: one look comes 13 s late) spends one slice, not 13 s; a host that never runs
    /// the wait ends it at six windows, and the failure says so.
    #[test]
    fn a_deadline_does_not_run_while_the_host_does_not_run_the_wait() {
        let mut d = Deadline::new(Duration::from_secs(10), None);
        let mut at = begins(&mut d);
        at += Duration::from_millis(100);
        assert_eq!(d.left_at(at, false), Duration::from_millis(9900));
        at += Duration::from_secs(13);
        assert_eq!(d.left_at(at, false), Duration::from_millis(9800));
        assert_eq!(d.ended(Duration::from_secs(10)), "within 10000 ms");
        for _ in 0..5 {
            at += Duration::from_secs(13);
            d.left_at(at, false);
        }
        assert!(d.left_at(at + Duration::from_secs(13), false).is_zero());
        let said = d.ended(Duration::from_secs(10));
        assert!(said.contains("the host did not run the wait for"), "{said}");
    }

    /// A hub that stays on its disk is not waited for without end (c51-all2: a 30 s wait ran 3 min while a thread of the
    /// hub stayed in `D`, until the stage's guard stopped the shard): its disk time is not charged for two windows, then it
    /// is, and the failure names it.
    #[test]
    fn a_hub_that_stays_on_its_disk_ends_the_wait_after_two_windows_of_disk_time() {
        let ms = Duration::from_millis;
        let mut held = Deadline::new(Duration::from_secs(1), Some(1));
        let mut at = stund::real::instant();
        let mut ended_after = None;
        for n in 1..=40u64 {
            at += ms(100);
            if held.left_credited(at, true, Duration::ZERO).is_zero() {
                ended_after = Some(n * 100);
                break;
            }
        }
        let after = ended_after.expect("the wait ended");
        assert!(
            (3000..=3200).contains(&after),
            "two windows of disk time, then the window: ended after {after} ms"
        );
        let said = held.ended(Duration::from_secs(1));
        assert!(said.contains("the hub waited on its disk"), "{said}");
    }

    /// A wait whose window is not charged (the hub on its disk) still ends before the row's bound, and says so: the watchdog
    /// would end the row with no answer to its `on_failure`.
    #[test]
    fn a_wait_ends_before_the_rows_bound_whatever_is_not_charged() {
        let s = Duration::from_secs;
        let start = stund::real::instant();
        row_waits_until(start + s(110));
        let mut d = Deadline::new(s(100), Some(1));
        let mut at = start;
        for _ in 0..1099 {
            at += Duration::from_millis(100);
            assert!(!d.left_credited(at, true, Duration::ZERO).is_zero());
        }
        assert!(
            d.left_credited(start + s(110), true, Duration::ZERO)
                .is_zero()
        );
        assert!(
            d.ended(s(100)).starts_with("before the row's bound"),
            "{}",
            d.ended(s(100))
        );
    }

    /// A hub that is slow by itself (free to run, not on its disk) ends the window at its limit, and the failure names no
    /// machine time; one that waited on its disk and was kept from running ends later, and the failure names both parts.
    #[test]
    fn a_hub_slow_by_itself_fails_the_window_and_a_held_one_names_its_machine_time() {
        let ms = Duration::from_millis;
        let mut slow = Deadline::new(Duration::from_secs(1), Some(1));
        let mut at = stund::real::instant();
        for _ in 0..10 {
            at += ms(100);
            slow.left_credited(at, false, Duration::ZERO);
        }
        assert!(
            slow.left_credited(at + ms(100), false, Duration::ZERO)
                .is_zero()
        );
        assert_eq!(slow.ended(Duration::from_secs(1)), "within 1000 ms");

        let mut held = Deadline::new(Duration::from_secs(1), Some(1));
        let mut at = stund::real::instant();
        // the first look is the baseline: eleven looks, ten stretches
        for _ in 0..11 {
            at += ms(100);
            held.left_credited(at, true, Duration::ZERO);
        }
        at += ms(100);
        let left = held.left_credited(at, false, ms(50));
        assert!(!left.is_zero(), "{left:?}: the hub's own time is not spent");
        let said = held.ended(Duration::from_secs(1));
        assert!(
            said.contains("1000 ms of the hub's own time")
                && said.contains("1000 ms the hub waited on its disk")
                && said.contains("50 ms the host kept it from running"),
            "{said}"
        );
    }

    /// A process of the stand-in process folder PROC: PID runs EXE on one thread, which is in STATE, and started CHILDREN.
    fn process(
        b: &saman::Blocking,
        proc: &Path,
        pid: u32,
        (exe, state): (&str, char),
        children: &str,
    ) {
        let task = proc.join(format!("{pid}/task/{pid}"));
        if !eitri::fs::present(b, &task) {
            eitri::fs::create_dir_all(b, &task).unwrap();
            eitri::fs::symlink(b, exe, proc.join(format!("{pid}/exe"))).unwrap();
        }
        for (name, text) in [
            ("stat", format!("{pid} (a name) {state} 1 1")),
            ("schedstat", "0 0 0".to_string()),
            ("children", children.to_string()),
        ] {
            eitri::fs::write(b, task.join(name), text).unwrap();
        }
    }

    /// Looks at D every 100 ms from AT for FOR_MS, in the time that the test gives: the end, and the time left there.
    fn looks(
        b: &saman::Blocking,
        d: &mut Deadline,
        mut at: stund::real::Instant,
        for_ms: u64,
    ) -> (stund::real::Instant, Duration) {
        let mut left = d.left_looked(b, at);
        for _ in 0..for_ms / 100 {
            at += Duration::from_millis(100);
            left = d.left_looked(b, at);
        }
        (at, left)
    }

    /// The order of ls3t2 (2026-12-29): the hub started its agent and is idle, and the agent's process waits on a disk that
    /// stands still for longer than the window. That time is not the hub's: the wait goes on, says whose disk it was, and
    /// still ends when the agent has its disk back and says nothing.
    #[test]
    fn a_window_does_not_charge_the_disk_time_of_an_agent_that_the_hub_started() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let proc = d.path();
            process(b, proc, 10, ("/bin/hub", 'S'), "30");
            process(b, proc, 30, ("/bin/agent", 'D'), "");
            let window = Duration::from_secs(5);
            let mut wait = Deadline::watching(window, vec![10]).of_hub(Some(10));
            wait.proc = proc.to_path_buf();
            let (at, left) = looks(b, &mut wait, stund::real::instant(), 6000);
            assert!(
                !left.is_zero(),
                "the agent's disk time was charged to the hub: {}",
                wait.ended(window)
            );
            process(b, proc, 30, ("/bin/agent", 'S'), "");
            let (_, left) = looks(b, &mut wait, at, 5100);
            assert!(left.is_zero(), "{left:?}: an agent that says nothing");
            let said = wait.ended(window);
            assert!(
                said.contains("0 ms the hub waited on its disk")
                    && said.contains("6000 ms a program that it started waited on its disk"),
                "{said}"
            );
        })
        .unwrap();
    }

    /// An agent that stays on its disk ends the wait after two windows of disk time, as a hub does.
    #[test]
    fn an_agent_that_stays_on_its_disk_ends_the_wait_after_two_windows_of_disk_time() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let proc = d.path();
            process(b, proc, 10, ("/bin/hub", 'S'), "30");
            process(b, proc, 30, ("/bin/agent", 'D'), "");
            let mut wait = Deadline::watching(Duration::from_secs(1), vec![10]).of_hub(Some(10));
            wait.proc = proc.to_path_buf();
            let (at, left) = looks(b, &mut wait, stund::real::instant(), 2000);
            assert!(!left.is_zero(), "two windows are not charged");
            let (_, left) = looks(b, &mut wait, at, 1200);
            assert!(left.is_zero(), "{left:?}: the third one is");
        })
        .unwrap();
    }

    /// The programs of a hub are its agents and what these started. A service of the hub runs the hub's own program: its disk
    /// time is charged, because it works for many callers and a hub that hangs must not hide behind it.
    #[test]
    fn a_hubs_programs_are_its_agents_and_not_its_services() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let proc = d.path();
            process(b, proc, 10, ("/bin/hub", 'S'), "20 30");
            process(b, proc, 20, ("/bin/hub", 'D'), "21");
            process(b, proc, 21, ("/bin/git", 'D'), "");
            process(b, proc, 30, ("/bin/agent", 'S'), "31");
            process(b, proc, 31, ("/bin/tool", 'S'), "");
            assert_eq!(programs_of(b, proc, 10), [30, 31]);
            let mut wait = Deadline::watching(Duration::from_secs(1), vec![10]).of_hub(Some(10));
            wait.proc = proc.to_path_buf();
            let (_, left) = looks(b, &mut wait, stund::real::instant(), 1100);
            assert!(left.is_zero(), "{left:?}: a service's disk time");
        })
        .unwrap();
    }

    /// The kernel's own folder says which programs a process started: the shell is the hub here, and `cat` its agent, which
    /// answers a line once it runs.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_kernel_names_the_programs_that_a_process_started() {
        saman::entry(|b| {
            let mut hub = Command::new("sh")
                .args(["-c", "exec 3<&0; cat <&3 & wait"])
                .spawn(b, Io::Pipe, Io::Pipe, Io::Null)
                .unwrap();
            let mut to = hub.stdin.take().unwrap();
            let mut from = BufReader::new(hub.stdout.take().unwrap());
            to.write_all(b"here\n").unwrap();
            to.flush().unwrap();
            let mut line = String::new();
            from.read_line(&mut line).unwrap();
            assert_eq!(line, "here\n");
            let programs = programs(b, hub.id());
            // the end of its input ends `cat`, and then the shell
            drop(to);
            hub.wait().unwrap();
            assert_eq!(programs.len(), 1, "{programs:?}");
        })
        .unwrap();
    }

    /// The set of a wait's processes holds each once, in order, and skips what is not there.
    #[test]
    fn the_watched_set_is_the_hub_and_the_others_once_each() {
        assert_eq!(
            watched(Some(5), [Some(7), None, Some(5), Some(9), Some(7)]),
            vec![5, 7, 9]
        );
        assert_eq!(watched(None, [Some(3), None]), vec![3]);
        assert!(watched(None, [None, None]).is_empty());
    }

    /// A window is the own time of the processes it is given, so a wait on a bridge looks at the bridge too, and a
    /// window with no process to look at is not made for a wait that has one.
    #[test]
    fn a_connections_window_watches_its_hub_and_its_child() {
        saman::entry(|b| {
            let child = Command::new("cat")
                .spawn(b, Io::Pipe, Io::Pipe, Io::Null)
                .unwrap();
            let child_pid = child.id();
            let mut conn = Conn::from_child(child).unwrap();
            // a pid that is not the hub's here: the set is read, no process is looked at
            conn.hub_pid = Some(1);
            let d = conn.deadline(Duration::from_secs(5));
            assert_eq!(d.pids(), [1, child_pid]);
            // no hub (a row with none): the child alone
            conn.hub_pid = None;
            assert_eq!(conn.deadline(Duration::from_secs(5)).pids(), [child_pid]);
        })
        .unwrap();
    }

    /// The entries a row wants come in one event or in two: the step holds in both, takes the events of its session
    /// only, and fails (naming what it saw) when an entry never comes.
    #[test]
    fn entries_gathered_over_events_hold_whatever_the_event_count() {
        use serde_json::json;
        saman::entry(|b| {
            let wants = vec![
                json!({"type": "error", "text": "refused"}),
                json!({"type": "agent", "text": "reject"}),
            ];
            let line = |id: &str, entries: Value| {
                format!("{}\n", json!({"event": "agent-entries", "data": {"id": id, "entries": entries}}))
            };
            for split in [true, false] {
                let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
                let mut conn = Conn::from_stream(ours).unwrap();
                let first = json!([[0, {"type": "user", "text": "x"}], [1, {"type": "error", "text": "refused"}]]);
                let second = json!([[2, {"type": "agent", "text": "reject"}]]);
                theirs.write_all(line("other", second.clone()).as_bytes()).unwrap();
                if split {
                    theirs.write_all(line("s1", first).as_bytes()).unwrap();
                    theirs.write_all(b"{\"event\":\"budget\"}\n").unwrap();
                    theirs.write_all(line("s1", second).as_bytes()).unwrap();
                } else {
                    let both = json!([[1, {"type": "error", "text": "refused"}], [2, {"type": "agent", "text": "reject"}]]);
                    theirs.write_all(line("s1", both).as_bytes()).unwrap();
                }
                let mut caps = Captures::default();
                conn.expect_entries(b, "s1", &wants, Duration::from_secs(5), &mut caps)
                    .unwrap();
                // the other session's event and the budget line stay for the next step
                let kept: Vec<Value> = conn.buf.iter().map(|l| as_json(l)).collect();
                assert!(kept.iter().all(|v| v["data"]["id"] != "s1"), "{kept:?}");
                assert!(kept.iter().any(|v| v["data"]["id"] == "other"), "{kept:?}");
            }
            let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            let mut conn = Conn::from_stream(ours).unwrap();
            theirs
                .write_all(line("s1", json!([[1, {"type": "error", "text": "refused"}]])).as_bytes())
                .unwrap();
            drop(theirs);
            let said = conn
                .expect_entries(b, "s1", &wants, Duration::from_secs(5), &mut Captures::default())
                .unwrap_err();
            assert!(said.contains("reject") && said.contains("refused"), "{said}");
        })
        .unwrap();
    }

    #[test]
    fn schedstat_gives_a_threads_run_delay() {
        assert_eq!(parse_run_delay("123456 7000000 12\n"), Some(7_000_000));
        assert_eq!(parse_run_delay("0 0 0"), Some(0));
        assert_eq!(parse_run_delay("garbage"), None);
        assert_eq!(parse_run_delay("1"), None);
        assert_eq!(parse_run_delay(""), None);
    }

    #[test]
    fn starvation_is_the_busiest_threads_increase_not_the_sum() {
        let before: BTreeMap<u32, u64> = [(1, 100), (2, 500)].into();
        // thread 1 +200, thread 2 +100, thread 3 is new (counts from its start)
        let now: BTreeMap<u32, u64> = [(1, 300), (2, 600), (3, 900)].into();
        assert_eq!(starved_since(&before, &now), Duration::from_nanos(900));
        // a thread that ended is no increase; nothing seen before is the first look
        assert_eq!(
            starved_since(&now, &[(1, 300)].into()),
            Duration::ZERO,
            "no thread waited longer"
        );
        assert_eq!(
            starved_since(&BTreeMap::new(), &BTreeMap::new()),
            Duration::ZERO
        );
    }

    /// The hub kept from running for part of a stretch is not charged for that part, and the rest is.
    #[test]
    fn a_deadline_does_not_run_while_the_hub_is_kept_from_running() {
        let mut d = Deadline::new(Duration::from_secs(5), None);
        let ms = Duration::from_millis;
        let mut at = begins(&mut d);
        at += ms(100);
        assert_eq!(d.left_credited(at, false, ms(60)), ms(4960));
        at += ms(100);
        assert_eq!(d.left_credited(at, false, ms(100)), ms(4960));
        at += ms(100);
        assert_eq!(d.left_credited(at, false, Duration::ZERO), ms(4860));
    }

    /// A hub's own look: the first one is the baseline (nothing credited), the next credits what its busiest thread was
    /// kept from running since.
    #[test]
    fn a_looked_at_hub_credits_what_its_busiest_thread_was_kept_from_running() {
        let mut d = Deadline::new(Duration::from_secs(5), Some(1));
        let ms = Duration::from_millis;
        let mut at = begins(&mut d);
        let delay = |tid: u32, ms: u64| -> Option<BTreeMap<u32, u64>> {
            Some([(tid, ms * 1_000_000), (tid + 1, 0)].into())
        };
        at += ms(100);
        // a thread already 900 ms behind at the first look: the baseline, not this wait's
        assert_eq!(d.left_seen(at, false, delay(1, 900)), ms(4900));
        at += ms(100);
        // 60 ms more behind over a 100 ms stretch: 40 ms charged
        assert_eq!(d.left_seen(at, false, delay(1, 960)), ms(4860));
        // a hub nobody looked at (no pid) credits nothing
        at += ms(100);
        assert_eq!(d.left_seen(at, false, None), ms(4760));
    }

    #[test]
    fn a_missing_process_is_not_blocked_on_the_disk() {
        saman::entry(|b| {
            assert!(!blocked_on_disk(b, Path::new(PROC), u32::MAX));
        })
        .unwrap();
    }

    // HMAC-SHA256 computed with `openssl dgst -sha256 -hmac` (a separate implementation) over the same texts.
    const CAP: &str = "abababababababababababababababababababababababababababababababab";
    const HUB: &str = "00112233445566778899aabbccddeeff";
    const CLIENT: &str = "000102030405060708090a0b0c0d0e0f";

    #[test]
    fn the_pack_grammars_a_run_was_pointed_at_reach_its_hubs() {
        saman::entry(|b| {
            // the hub parses code with them (`test/packs/hub-grammars.sh`); without them a Pattern or Symbol search says
            // "no grammar for rust" (the macOS conformance run's search/run-pattern)
            let root = Root::new(b).unwrap();
            let caller = |k: &str| match k {
                "DRGNX_PACK_LOCK" => Some("/packs/drgnx.lock.toml".to_owned()),
                "DRGNX_PACK_GRAMMARS" => Some("/packs/grammars".to_owned()),
                _ => None,
            };
            let env = root.base_env_from(b, vec![], caller);
            assert_eq!(
                (env.get("DRGNX_PACK_LOCK"), env.get("DRGNX_PACK_GRAMMARS")),
                (
                    Some(&"/packs/drgnx.lock.toml".to_owned()),
                    Some(&"/packs/grammars".to_owned())
                )
            );
        })
        .unwrap();
    }

    // the hubs of a root write their stalls to a file of the root (not the caller's), and a `stalled:` line in it is read
    #[test]
    fn a_stall_in_a_roots_stall_file_is_read() {
        saman::entry(|b| {
            let root = Root::new(b).unwrap();
            let env = root.base_env_from(b, vec![], |_| Some("/elsewhere".to_owned()));
            let file = root.path().join("stalls");
            assert_eq!(
                env.get("DRGNX_RATATOSKR_STALL_FILE").map(String::as_str),
                file.to_str()
            );
            assert_eq!(stalls(b, &root), None, "no file, no stall");
            eitri::fs::write(b, &file, "1.000 pid 7 late 12 ms; nothing\n").unwrap();
            assert_eq!(stalls(b, &root), None, "a detail is no stall");
            eitri::fs::write(
                b,
                &file,
                "1.000 pid 7 late 12 ms; nothing\n2.000 pid 7 stalled: late 300 ms; the-task\n",
            )
            .unwrap();
            let said = stalls(b, &root);
            assert!(
                said.as_deref().is_some_and(|s| s.contains("the-task")),
                "{said:?}"
            );
        })
        .unwrap();
    }

    #[test]
    fn a_scenario_hub_logs_the_turn_stages_unless_told_otherwise() {
        saman::entry(|b| {
            let root = Root::new(b).unwrap();
            let env = root.base_env(b, vec![]);
            let want = stig::var("DRGNX_RATATOSKR_LOG")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| HUB_LOG.into());
            assert_eq!(env.get("DRGNX_RATATOSKR_LOG"), Some(&want));
            // a row's own level wins
            let env = root.base_env(b, vec![("DRGNX_RATATOSKR_LOG".into(), "warn".into())]);
            assert_eq!(
                env.get("DRGNX_RATATOSKR_LOG").map(String::as_str),
                Some("warn")
            );
        })
        .unwrap();
    }

    /// Catches: a target of the filter that names no module any more, so the lines it asks for are never in a failure's log
    /// (the sessions moved to a crate of their own, and a red run did not say where its turn stopped).
    #[test]
    fn each_target_of_the_hubs_log_is_one_that_logs() {
        saman::entry(|b| {
            let hub = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let stages = eitri::fs::read_to_string(b, hub.join("eykt/src/stages.rs")).unwrap();
            let targets = HUB_LOG.split(',').filter_map(|d| d.split_once('='));
            for (target, _) in targets {
                let (krate, module) = target.split_once("::").unwrap();
                let at = hub.join(krate).join("src").join(module.replace("::", "/"));
                let is_module = eitri::fs::present(b, at.with_extension("rs"));
                let named = stages.contains(&format!("target: \"{target}\""));
                assert!(is_module || named, "nothing logs as {target}");
            }
        })
        .unwrap();
    }

    // a panic in a scenario's hub names its site in the hub's log (the 2026-12-10 "no reactor" panic had no backtrace); a row's
    // own value wins
    #[test]
    fn a_scenario_hub_backtraces_a_panic_unless_told_otherwise() {
        saman::entry(|b| {
            let root = Root::new(b).unwrap();
            let env = root.base_env(b, vec![]);
            assert_eq!(env.get("RUST_BACKTRACE").map(String::as_str), Some("1"));
            let env = root.base_env(b, vec![("RUST_BACKTRACE".into(), "0".into())]);
            assert_eq!(env.get("RUST_BACKTRACE").map(String::as_str), Some("0"));
        })
        .unwrap();
    }

    #[test]
    fn a_scenario_hub_reads_a_machine_of_room_whatever_the_hosts_disk_and_memory() {
        saman::entry(|b| {
            // the local runner's probe (`jord::linux::probe::Probe::machine`) reads the host's memory and disk for
            // admission, unless the exec folder holds a `test-machine.json` (`a_test_build_takes_the_machine_from_the_facts_file`);
            // the pressure is the look's, never this file's
            let root = Root::new(b).unwrap();
            root.base_env(b, vec![]);
            let file = root.path().join("state/drgnx/hub/exec/test-machine.json");
            let text = eitri::read_string(b, &file, eitri::SMALL_FILE)
                .unwrap_or_else(|e| panic!("no quiet machine at {}: {e}", file.display()));
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert!(v.get("psi").is_none(), "{v}");
            assert!(v["mem_available_mib"].as_u64() >= Some(32768));
            assert!(v["disk_free_gb"].as_u64() >= Some(100));
        })
        .unwrap();
    }

    #[test]
    fn proofs_match_an_independent_implementation() {
        assert_eq!(
            client_proof(CAP, HUB, CLIENT),
            "31b63f04bde8492a0cba48c28c35d938788d32050786abdd3f5afad3910f36d2"
        );
        assert_eq!(
            hub_proof(CAP, CLIENT, HUB),
            "6ebe405282bef89733779e7b41ed4c5ad4577e185df620c5a734bec2dc9a5e2e"
        );
        assert_ne!(
            client_proof(CAP, HUB, CLIENT),
            client_proof(CAP, CLIENT, HUB),
            "the order of the nonces counts"
        );
    }
}
