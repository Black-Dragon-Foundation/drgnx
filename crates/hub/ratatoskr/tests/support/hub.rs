//! A hub of the real binary in its own temporary root (`$TMPDIR`, short names so the socket path stays under 103
//! bytes) with a clean environment, so nothing reaches `~` or the user's runtime dir: the part of `support` that every
//! test binary which starts a hub uses whole. The `it` binary has it as `support::hub` (its other parts are
//! `support`'s); a binary that needs only a hub (`fleet`) has this file alone as its `support`. Its items name nothing
//! outside this file.

use holl::proc::{Command, Io};
use runstav::paths::{self, Env};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

#[path = "platform.rs"]
pub mod platform;

pub const BIN: &str = env!("CARGO_BIN_EXE_drgnx");

/// How long a wait for the hub may take before it is called failed. Never what makes anything pass.
pub const FAILED_AFTER: Duration = Duration::from_secs(30);

pub struct Root {
    pub dir: tempfile::TempDir,
    /// More variables for the hub and the CLI (a test-hooks override a row needs).
    pub extra: Vec<(String, String)>,
    /// How long a test may hold a hub of this root before it is called hung ([`HUNG_AFTER`]).
    pub hung_after: Duration,
}

impl Root {
    pub fn new(b: &saman::Blocking) -> Root {
        // by its real path: macOS's temporary folder is reached through the link `/var`, and `eitri` writes through none
        let tmp = eitri::fs::canonicalize(b, std::env::temp_dir()).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("r")
            .tempdir_in(tmp)
            .unwrap();
        for sub in ["h", "r", "s", "d", "t"] {
            eitri::fs::create_dir(b, dir.path().join(sub)).unwrap();
        }
        eitri::fs::set_permissions(
            b,
            dir.path().join("r"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        // the stand-in machine the hub reads for the battery, the load and the disk floor (`search::power::root`): on AC,
        // quiet, and a disk with room, whatever the build machine's own state (a full desktop disk paused tier 2)
        let q = dir.path().join("q");
        eitri::fs::create_dir_all(b, q.join("devices/system/cpu")).unwrap();
        eitri::fs::write(b, q.join("devices/system/cpu/online"), "0-3\n").unwrap();
        eitri::fs::write(b, q.join("loadavg"), "0.00 0.00 0.00 1/100 1\n").unwrap();
        eitri::fs::write(b, q.join("statvfs"), "1099511627776 2199023255552\n").unwrap();
        Root {
            dir,
            extra: vec![],
            hung_after: HUNG_AFTER,
        }
    }

    pub fn vars(&self) -> Vec<(String, String)> {
        let p = |s: &str| self.dir.path().join(s).to_string_lossy().into_owned();
        let mut v = vec![
            (stig::HOME_VAR.to_string(), p("h")),
            (stig::SYSTEM_RUNTIME_VAR.into(), p("r")),
            (stig::Xdg::State.var().into(), p("s")),
            (stig::Xdg::Data.var().into(), p("h/xd")),
            (stig::Xdg::Config.var().into(), p("h/xc")),
            (stig::Xdg::Cache.var().into(), p("h/xk")),
            ("DRGNX_DATA_DIR".into(), p("d")),
            ("DRGNX_CONFIG_DIR".into(), p("h/c")),
            ("TMPDIR".into(), p("t")),
            ("RATATOSKR_SUPERVISOR".into(), "none".into()),
            // no test hub reads the login shell of the machine that builds: a test that means to gives its own
            ("SHELL".into(), "/bin/false".into()),
            ("DRGNX_TEST_POWER_ROOT".into(), p("q")),
            // the build machine's disk speed never holds tier 2 of a test hub (`urdr::pressure::NEVER_MOVED_VAR`)
            ("DRGNX_TEST_DISK_NEVER_MOVED".into(), "1".into()),
            // the hub's stall detector says here when it found a task that held a runtime thread (`Hub`'s end reads it)
            ("DRGNX_RATATOSKR_STALL_FILE".into(), p("stalls")),
        ];
        if let Some(path) = stig::var("PATH") {
            v.push(("PATH".into(), path));
        }
        // the pack-built grammars the run was pointed at (test/packs/hub-grammars.sh): a hub parses code with them
        for k in ["DRGNX_PACK_LOCK", "DRGNX_PACK_GRAMMARS"] {
            if let Some(x) = stig::var(k) {
                v.push((k.into(), x));
            }
        }
        v.extend(self.extra.iter().cloned());
        v
    }

    pub fn socket(&self, b: &saman::Blocking) -> PathBuf {
        let vars = self.vars();
        let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        paths::socket_path(b, &Env::new(&pairs, unsafe { libc::geteuid() }))
    }

    /// Where the hub's stall detector writes (`DRGNX_RATATOSKR_STALL_FILE`).
    pub fn stall_file(&self) -> PathBuf {
        self.dir.path().join("stalls")
    }
}

/// The first line of the stall file FILE that says a stall (it holds `stalled:`; the others are details).
pub fn stalled_in(b: &saman::Blocking, file: &Path) -> Option<String> {
    eitri::fs::read_to_string(b, file)
        .ok()?
        .lines()
        .find(|l| l.contains("stalled:"))
        .map(str::to_owned)
}

pub struct Hub {
    pid: u32,
    /// The hub's exit status, sent by a thread that waits for the process (the one place that reaps it).
    pub(super) ended: std::sync::mpsc::Receiver<ExitStatus>,
    pub(super) stderr: PathBuf,
    pub(super) status: Option<ExitStatus>,
    /// The folder of the hub's root: its state folder is in it.
    root: PathBuf,
    pub(super) stalls: PathBuf,
    pub(super) stalls_expected: bool,
    /// [`Hub::end`] ran: the drop has nothing left to do.
    done: bool,
    /// Dropped with the hub: the end of the evidence thread's wait ([`HUNG_AFTER`]).
    _alive: std::sync::mpsc::Sender<()>,
}

/// A test that still holds its hub after this long is hung: the hub's stall dump and logs go to stderr (nextest keeps
/// a failed test's stderr, and kills a hung one at 300 s with none) and the test process ends. No test of the hub's
/// binary needs 120 s; a row that builds a real project sets its own ([`Root::hung_after`]).
const HUNG_AFTER: Duration = Duration::from_secs(120);

/// The most of one file that the evidence quotes.
const QUOTE: usize = 60_000;

/// The most lines of a log that the evidence quotes, its last ones.
const TAIL: usize = 80;

fn quote(b: &saman::Blocking, path: &Path, tail_lines: Option<usize>) -> String {
    let text = eitri::fs::read_to_string(b, path).unwrap_or_default();
    let shown: String = match tail_lines {
        Some(n) => {
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(n)..].join("\n")
        }
        None => text.chars().take(QUOTE).collect(),
    };
    format!("---- {} ----\n{shown}", path.display())
}

/// Every file under DIR, at most DEPTH folders down.
pub(super) fn files_under(b: &saman::Blocking, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            if depth > 0 {
                files_under(b, &p, depth - 1, out);
            }
        } else {
            out.push(p);
        }
    }
}

/// The files under STATE, a hub's state folder, as evidence. A closed list is quoted, by name: the hub's log, its stack
/// dumps and its last stall. Every other file is only a name and a size: a store's bytes say nothing here, and a key,
/// which can be text, is never printed, a test's neither.
pub(super) fn files_evidence(b: &saman::Blocking, state: &Path) -> String {
    /// Whether NAME is PRE, a date or a number, and END.
    fn dated(name: &str, pre: &str, end: &str) -> bool {
        name.strip_prefix(pre)
            .and_then(|rest| rest.strip_suffix(end))
            .is_some_and(|at| !at.is_empty() && at.bytes().all(|c| c.is_ascii_digit() || c == b'-'))
    }
    let mut files = Vec::new();
    files_under(b, state, 6, &mut files);
    let said = files.iter().map(|f| {
        let name = f.file_name().unwrap_or_default().to_string_lossy();
        if dated(&name, "stacks-", ".txt") {
            quote(b, f, None)
        } else if dated(&name, "hub-", ".jsonl") || name == "last-stall.txt" {
            quote(b, f, Some(TAIL))
        } else {
            let size = eitri::fs::metadata(b, f).map_or(0, |m| m.len());
            format!("---- {} ({size} bytes, not quoted) ----", f.display())
        }
    });
    said.collect::<Vec<_>>().join("\n")
}

/// What a hub that hangs or answers late leaves: the stall file, its state folder ([`files_evidence`]), the tail of its
/// stderr, how long the machine's work waits now for the CPU, the disk and memory, and what each thread of the hub and of
/// its services is doing.
pub(super) fn hung_evidence(
    b: &saman::Blocking,
    root: &Path,
    stderr: &Path,
    stalls: &Path,
    pid: u32,
) {
    annall::err_line(&format!("the evidence of the test hub (pid {pid}) follows"));
    annall::err_line(&quote(b, stalls, None));
    annall::err_line(&files_evidence(b, &root.join("s")));
    annall::err_line(&quote(b, stderr, Some(TAIL)));
    for line in machine_evidence(b, pid) {
        annall::err_line(&line);
    }
}

/// The pressure of the machine, then each thread of the hub PID and of its services: its name, its state and the kernel's
/// wait. All of one moment, so a thread that waits for the disk stands beside the pressure of the disk.
pub(super) fn machine_evidence(b: &saman::Blocking, pid: u32) -> Vec<String> {
    let read = |path: PathBuf| {
        let text = eitri::fs::read_to_string(b, path).unwrap_or_default();
        text.trim().to_owned()
    };
    let mut lines: Vec<String> = ["cpu", "io", "memory"]
        .iter()
        .map(|of| {
            let said = read(platform::proc("pressure").join(of));
            format!("pressure {of}: {}", said.replace('\n', " | "))
        })
        .collect();
    let mut processes = vec![("hub".to_owned(), pid)];
    let mut threads = Vec::new();
    let mut at = 0;
    while let Some((what, pid)) = processes.get(at).cloned() {
        at += 1;
        let tasks = platform::proc(format!("{pid}/task"));
        for task in eitri::fs::read_dir(b, &tasks)
            .into_iter()
            .flatten()
            .flatten()
        {
            let task = task.path();
            let status = read(task.join("status"));
            let state = status.lines().find_map(|l| l.strip_prefix("State:"));
            threads.push(format!(
                "{what} (pid {pid}) thread {} {} state={} wchan={}",
                task.file_name().unwrap_or_default().to_string_lossy(),
                read(task.join("comm")),
                state.unwrap_or("gone").trim(),
                read(task.join("wchan"))
            ));
            // the hub's children that are its services; the program of a job is none of them
            if pid == processes[0].1 {
                for child in read(task.join("children")).split_whitespace() {
                    let command = read(platform::proc(format!("{child}/cmdline")));
                    let mut args = command.split('\0').skip(1);
                    if let (Some("service"), Some(name), Ok(child)) =
                        (args.next(), args.next(), child.parse())
                    {
                        processes.push((format!("service {name}"), child));
                    }
                }
            }
        }
    }
    lines.append(&mut threads);
    lines
}

impl Hub {
    /// The hub run from the binary at BIN (a copy the test may replace: an update), its stderr in `hub-N.err`.
    pub fn start_from(
        b2: &saman::Blocking,
        bin: &Path,
        root: &Root,
        n: usize,
        extra: &[&str],
    ) -> Hub {
        let stderr = root.dir.path().join(format!("hub-{n}.err"));
        let mut child = Command::new(bin)
            .args([
                "serve",
                "--foreground",
                "--parent-pid",
                &std::process::id().to_string(),
            ])
            .args(extra)
            .env_clear()
            .envs(root.vars())
            .current_dir(root.dir.path())
            .spawn(
                b2,
                Io::Null,
                Io::Null,
                Io::file(eitri::open_append(b2, &stderr, Some(0o666)).unwrap()),
            )
            .unwrap();
        let pid = child.id();
        let (tx, ended) = std::sync::mpsc::channel();
        saman::spawn_thread("hub-wait", move |_b| {
            annall::done(tx.send(child.wait().unwrap()), "tx send");
        })
        .unwrap();
        let hung_after = root.hung_after;
        let (alive, watched) = std::sync::mpsc::channel::<()>();
        let (dir, err, stall) = (
            root.dir.path().to_path_buf(),
            stderr.clone(),
            root.stall_file(),
        );
        saman::spawn_thread("hub-hung", move |b| {
            // the wait ends with the hub's drop (the channel closes); only the deadline is a timeout, and it is the
            // test's own bound for a hung hub: no event can say a test is stuck
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                saman::recv_timeout(b, &watched, hung_after)
            {
                annall::err_line(&format!("held for {hung_after:?}"));
                hung_evidence(b, &dir, &err, &stall, pid);
                std::process::exit(101);
            }
        })
        .unwrap();
        Hub {
            pid,
            ended,
            stderr,
            status: None,
            root: root.dir.path().to_path_buf(),
            stalls: root.stall_file(),
            stalls_expected: false,
            done: false,
            _alive: alive,
        }
    }

    /// The hub's end, which every test that starts a hub calls: SIGTERM, its exit waited for (SIGKILL when it ignores
    /// the signal: a failure of its own, and no process is left behind), and the stall check: a task that held a thread
    /// of the hub's runtime fails the test (unless the test expects it).
    pub fn end(mut self, b: &saman::Blocking) {
        self.done = true;
        self.term();
        if self.status.is_none() {
            match saman::recv_timeout(b, &self.ended, FAILED_AFTER) {
                Ok(_) => {}
                // we stopped waiting for the hub to end: it is killed, and waited for once more
                Err(_) => {
                    unsafe { libc::kill(self.pid() as i32, libc::SIGKILL) };
                    annall::done(saman::recv_timeout(b, &self.ended, FAILED_AFTER), "hub");
                }
            }
        }
        if let Some(said) = stalled_in(b, &self.stalls)
            && !self.stalls_expected
        {
            // all that names the first stalled beat: the whole stall file, the hub's stderr, which holds every warning
            // and error of its log (annall's stderr layer) and its panics, and its state folder: the stack dumps say
            // what each thread and task did, and the folder goes with the test
            let file = eitri::fs::read_to_string(b, &self.stalls).unwrap_or_default();
            panic!(
                "the hub stalled: {said}\nthe stall file:\n{file}\nthe hub's stderr (its log's warnings and errors):\n{}\n{}",
                self.stderr_text(b),
                files_evidence(b, &self.root.join("s"))
            );
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn exited(&mut self) -> Option<ExitStatus> {
        if self.status.is_none() {
            self.status = self.ended.try_recv().ok();
        }
        self.status
    }

    /// Returns when the hub answers a ping. This one is a look repeated (the hub says nothing when it is ready); it
    /// ends at once, with the hub's stderr, when the hub ended, and `FAILED_AFTER` only bounds a failure.
    pub fn wait_ready(&mut self, b: &saman::Blocking, socket: &Path) {
        skuld::wait_until(
            "the hub answers a ping (its stderr is in the hub's log)",
            FAILED_AFTER.as_secs(),
            || {
                if ping(b, socket) {
                    return Some(());
                }
                if let Some(s) = self.exited() {
                    panic!("the hub ended with {s}: {}", self.stderr_text(b));
                }
                None
            },
        );
        // the hub answers before the processes of its services run, and a question to a service is an error until then
        skuld::wait_until(
            "each service of the hub runs (its stderr is in the hub's log)",
            FAILED_AFTER.as_secs(),
            || services_run(b, socket).then_some(()),
        );
    }

    pub fn stderr_text(&self, b: &saman::Blocking) -> String {
        eitri::fs::read_to_string(b, &self.stderr).unwrap_or_default()
    }

    pub fn term(&mut self) {
        if self.exited().is_none() {
            unsafe { libc::kill(self.pid() as i32, libc::SIGTERM) };
        }
    }
}

impl Drop for Hub {
    /// A hub not ended ([`Hub::end`]): no process is left behind, and a test that did not fail already fails for it.
    /// A test that fails while it holds the hub (an answer that is missing or later than its limit, any assertion) first
    /// gets the hub's evidence in its output ([`hung_evidence`]): the root and the process go with the test. No wait
    /// here: the end does those.
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if std::thread::panicking() {
            saman::unwinding(|b| {
                hung_evidence(b, &self.root, &self.stderr, &self.stalls, self.pid)
            });
        }
        if self.exited().is_none() {
            unsafe { libc::kill(self.pid() as i32, libc::SIGKILL) };
        }
        if !std::thread::panicking() {
            panic!("a test hub was dropped without `Hub::end`");
        }
    }
}

/// Whether the hub at SOCKET answers `ping` with its pid (the challenge line comes first).
pub fn ping(b: &saman::Blocking, socket: &Path) -> bool {
    let Ok(mut stream) = eitri::socket::connect_unix(b, socket) else {
        return false;
    };
    annall::done(
        stream.set_read_timeout(Some(Duration::from_millis(500))),
        "hub",
    );
    let Ok(read) = stream.try_clone() else {
        return false;
    };
    let mut reader = BufReader::new(read);
    if writeln!(stream, "{}", json!({"id": 0, "method": "ping"})).is_err() {
        return false;
    }
    answer(&mut reader, 0).is_some_and(|v| v["result"]["pid"].is_number())
}

/// The answer ID of a hub that has just been asked: one of the next lines (the challenge comes first).
fn answer(reader: &mut impl BufRead, id: u64) -> Option<Value> {
    for _ in 0..3 {
        let mut s = String::new();
        if reader.read_line(&mut s).ok()? == 0 {
            return None;
        }
        let v: Value = serde_json::from_str(&s).unwrap();
        if v["id"] == id {
            return Some(v);
        }
    }
    None
}

/// Whether the process of each service that the hub at SOCKET keeps runs.
fn services_run(b: &saman::Blocking, socket: &Path) -> bool {
    services(b, socket).is_some_and(|all| all.iter().all(|s| s["state"] == "running"))
}

/// What `services/list` says to a user of the hub at SOCKET; none when the hub does not answer now.
fn services(b: &saman::Blocking, socket: &Path) -> Option<Vec<Value>> {
    let listed = ask(b, socket, "services/list", json!({}))?;
    listed["result"]["services"].as_array().cloned()
}

/// A user's connection to the hub at SOCKET on which METHOD with PARAMS is sent, as id 1, and no answer read yet.
pub fn send(
    b: &saman::Blocking,
    socket: &Path,
    method: &str,
    params: Value,
) -> Option<BufReader<std::os::unix::net::UnixStream>> {
    use runstav::proof;
    let mut stream = eitri::socket::connect_unix(b, socket).ok()?;
    stream.set_read_timeout(Some(FAILED_AFTER)).ok()?;
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut challenge = String::new();
    reader.read_line(&mut challenge).ok()?;
    let challenge: Value = serde_json::from_str(&challenge).ok()?;
    let cap = proof::Cap::read(b, &paths::cap_path(socket)).ok()?;
    let mine = proof::nonce().ok()?;
    let proof = proof::client_proof(&cap, challenge["data"]["nonce"].as_str()?, &mine);
    let hello = json!({"proto": 1, "nonce": mine, "proof": proof});
    writeln!(
        stream,
        "{}",
        json!({"id": 0, "method": "hello", "params": hello})
    )
    .ok()?;
    answer(&mut reader, 0)?.get("result")?;
    writeln!(
        stream,
        "{}",
        json!({"id": 1, "method": method, "params": params})
    )
    .ok()?;
    Some(reader)
}

/// The hub's answer to METHOD with PARAMS from a user; none when the hub does not answer now.
pub fn ask(b: &saman::Blocking, socket: &Path, method: &str, params: Value) -> Option<Value> {
    answer(&mut send(b, socket, method, params)?, 1)
}
