//! What the tests against the real binary share: a hub in its own temporary root (`$TMPDIR`, short names so the
//! socket path stays under 103 bytes) with a clean environment, so nothing reaches `~` or the user's runtime dir, and a
//! line client.  Each test file uses part of it.
#![allow(dead_code)]

use ratatoskr::proc::{Command, Io};
use runstav::paths::{self, Env};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const BIN: &str = env!("CARGO_BIN_EXE_ratatoskr");

pub struct Root {
    pub dir: tempfile::TempDir,
    /// More variables for the hub and the CLI (a test-hooks override a row needs).
    pub extra: Vec<(String, String)>,
}

impl Root {
    pub fn new(b: &saman::Blocking) -> Root {
        let dir = tempfile::Builder::new().prefix("r").tempdir().unwrap();
        for sub in ["h", "r", "s", "d", "t"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        std::fs::set_permissions(dir.path().join("r"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        // the stand-in machine the hub reads for the battery, the load and the disk floor (`search::power::root`): on AC,
        // quiet, and a disk with room, whatever the build machine's own state (a full desktop disk paused tier 2)
        let q = dir.path().join("q");
        std::fs::create_dir_all(q.join("devices/system/cpu")).unwrap();
        eitri::fs::write(b, q.join("devices/system/cpu/online"), "0-3\n").unwrap();
        eitri::fs::write(b, q.join("loadavg"), "0.00 0.00 0.00 1/100 1\n").unwrap();
        eitri::fs::write(b, q.join("statvfs"), "1099511627776 2199023255552\n").unwrap();
        Root { dir, extra: vec![] }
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
            ("DRGNX_TEST_POWER_ROOT".into(), p("q")),
            // the hub's stall detector says here when it found a task that held a runtime thread (`Hub`'s end reads it)
            ("DRGNX_RATATOSKR_STALL_FILE".into(), p("stalls")),
        ];
        if let Ok(path) = std::env::var("PATH") {
            v.push(("PATH".into(), path));
        }
        // the pack-built grammars the run was pointed at (test/packs/hub-grammars.sh): a hub parses code with them
        for k in ["DRGNX_PACK_LOCK", "DRGNX_PACK_GRAMMARS"] {
            if let Ok(x) = std::env::var(k) {
                v.push((k.into(), x));
            }
        }
        v.extend(self.extra.iter().cloned());
        v
    }

    pub fn socket(&self) -> PathBuf {
        let vars = self.vars();
        let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        paths::socket_path(&Env::new(&pairs, unsafe { libc::geteuid() }))
    }

    pub fn log_dir(&self) -> PathBuf {
        self.dir.path().join("s/drgnx/hub/log")
    }

    /// Where the hub's stall detector writes (`DRGNX_RATATOSKR_STALL_FILE`).
    pub fn stall_file(&self) -> PathBuf {
        self.dir.path().join("stalls")
    }

    /// The first line of the stall file that says a stall (`stalled: …`), if the hub wrote one.
    pub fn stalled(&self, b: &saman::Blocking) -> Option<String> {
        stalled_in(b, &self.stall_file())
    }
}

/// The first line of the stall file FILE that says a stall (it holds `stalled:`; the others are details).
fn stalled_in(b: &saman::Blocking, file: &Path) -> Option<String> {
    eitri::fs::read_to_string(b, file)
        .ok()?
        .lines()
        .find(|l| l.contains("stalled:"))
        .map(str::to_owned)
}

/// How long a wait for the hub may take before it is called failed. Never what makes anything pass.
pub const FAILED_AFTER: Duration = Duration::from_secs(30);

pub struct Hub {
    pid: u32,
    /// The hub's exit status, sent by a thread that waits for the process (the one place that reaps it).
    ended: std::sync::mpsc::Receiver<ExitStatus>,
    stderr: PathBuf,
    status: Option<ExitStatus>,
    /// The root's stall file: the hub's end fails the test when it holds a stall.
    stalls: PathBuf,
    stalls_expected: bool,
    /// [`Hub::end`] ran: the drop has nothing left to do.
    done: bool,
}

impl Hub {
    pub fn start(root: &Root, n: usize) -> Hub {
        Hub::start_with(root, n, &[])
    }

    pub fn start_with(root: &Root, n: usize, extra: &[&str]) -> Hub {
        Hub::start_from(Path::new(BIN), root, n, extra)
    }

    /// [`Hub::start_with`], the hub run from the binary at BIN (a copy the test may replace: an update).
    pub fn start_from(bin: &Path, root: &Root, n: usize, extra: &[&str]) -> Hub {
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
                Io::Null,
                Io::Null,
                Io::file(eitri::open_append(&stderr, Some(0o666)).unwrap()),
            )
            .unwrap();
        let pid = child.id();
        let (tx, ended) = std::sync::mpsc::channel();
        saman::spawn_thread("hub-wait", move |_b| {
            annall::done(tx.send(child.wait().unwrap()), "tx send");
        })
        .unwrap();
        Hub {
            pid,
            ended,
            stderr,
            status: None,
            stalls: root.stall_file(),
            stalls_expected: false,
            done: false,
        }
    }

    /// The hub's end, which every test that starts a hub calls: SIGTERM, its exit waited for (SIGKILL when it ignores
    /// the signal: a failure of its own, and no process is left behind), and the stall check: a task that held a thread
    /// of the hub's runtime fails the test (unless [`Hub::stall_expected`]).
    pub fn end(mut self, b: &saman::Blocking) {
        self.done = true;
        self.term();
        if self.status.is_none() && self.ended.recv_timeout(FAILED_AFTER).is_err() {
            unsafe { libc::kill(self.pid() as i32, libc::SIGKILL) };
            annall::done(self.ended.recv_timeout(FAILED_AFTER), "mod");
        }
        if let Some(said) = stalled_in(b, &self.stalls)
            && !self.stalls_expected
        {
            panic!("the hub stalled: {said}");
        }
    }

    /// This hub's test blocks its workers on purpose: its end does not fail the test for the stall line.
    pub fn stall_expected(&mut self) {
        self.stalls_expected = true;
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

    /// The hub's exit status, when it has ended: waited for, not looked for.
    pub fn wait_exit(&mut self) -> ExitStatus {
        if self.status.is_none() {
            self.status = Some(
                self.ended
                    .recv_timeout(FAILED_AFTER)
                    .expect("the hub is still running"),
            );
        }
        self.status.unwrap()
    }

    /// Returns when the hub answers a ping. This one is a look repeated (the hub says nothing when it is ready); it
    /// ends at once, with the hub's stderr, when the hub ended, and `FAILED_AFTER` only bounds a failure.
    pub fn wait_ready(&mut self, b: &saman::Blocking, socket: &Path) {
        skuld::wait_until(
            "the hub answers a ping (its stderr is in the hub's log)",
            FAILED_AFTER.as_secs(),
            || {
                if ping(socket) {
                    return Some(());
                }
                if let Some(s) = self.exited() {
                    panic!("the hub ended with {s}: {}", self.stderr_text(b));
                }
                None
            },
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
    /// No wait and no read here: the end does those.
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if self.exited().is_none() {
            unsafe { libc::kill(self.pid() as i32, libc::SIGKILL) };
        }
        if !std::thread::panicking() {
            panic!("a test hub was dropped without `Hub::end`");
        }
    }
}

/// A connection, its lines read in order (the challenge first).  A gated one stamps each line it sends with the next
/// `__seq` of a count its connections share, as the delivery gate does.
pub struct Client {
    pub stream: UnixStream,
    pub reader: BufReader<UnixStream>,
    seq: Option<Arc<AtomicU64>>,
}

impl Client {
    pub fn open(socket: &Path) -> Client {
        let stream = UnixStream::connect(socket).unwrap();
        stream.set_read_timeout(Some(FAILED_AFTER)).unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Client {
            stream,
            reader,
            seq: None,
        }
    }

    /// A connection whose lines carry `__seq` from SEQ.
    pub fn gated(socket: &Path, seq: &Arc<AtomicU64>) -> Client {
        Client {
            seq: Some(seq.clone()),
            ..Client::open(socket)
        }
    }

    pub fn send(&mut self, mut v: Value) {
        if let Some(seq) = &self.seq {
            v["__seq"] = json!(seq.fetch_add(1, Ordering::SeqCst) + 1);
        }
        writeln!(self.stream, "{v}").unwrap();
    }

    pub fn line(&mut self) -> Option<Value> {
        let mut s = String::new();
        match self.reader.read_line(&mut s) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&s).unwrap()),
        }
    }

    /// The answer with ID; the lines before it are returned too.
    pub fn answer(&mut self, id: u64) -> (Value, Vec<Value>) {
        let mut before = vec![];
        loop {
            let v = self
                .line()
                .expect("the connection closed before the answer");
            if v["id"] == json!(id) {
                return (v, before);
            }
            before.push(v);
        }
    }

    /// `hello` with a valid proof, as id 0: a user connection.
    pub fn hello(&mut self, socket: &Path) {
        use runstav::proof;
        let challenge = self.line().expect("the challenge");
        let hub_nonce = challenge["data"]["nonce"].as_str().expect("a nonce");
        let cap = proof::Cap::read(&paths::cap_path(socket)).unwrap();
        let mine = proof::nonce().unwrap();
        self.send(json!({"id": 0, "method": "hello", "params": {
            "proto": 1, "nonce": mine, "proof": proof::client_proof(&cap, hub_nonce, &mine)}}));
        let (a, _) = self.answer(0);
        assert_eq!(a["result"]["class"], "user", "{a}");
    }

    /// The model volume's built-in model installed in the hub through `search/model-import` (call ID), as a user
    /// installs one: its files checked, then linked or copied, and its install row written. Files put into the cache by
    /// hand are no install.
    pub fn import_builtin(&mut self, id: u64) {
        let volume =
            std::env::var("DRGNX_TEST_MODELS").expect("DRGNX_TEST_MODELS names the model volume");
        let spec = hrafn_embed::default_model();
        self.send(
            json!({"id": id, "method": "search/model-import", "params": {
            "model": spec.id, "from": Path::new(&volume).join(spec.id)}}),
        );
        let (a, _) = self.answer(id);
        assert_eq!(a["result"]["model"], spec.id, "the import: {a}");
    }
}

/// `ratatoskr-mock`, in the test build's profile folder ([`skuld::profile_dir`]); built once when it is not there.
pub fn mock_binary() -> PathBuf {
    skuld::workspace_bin_built("domr", "ratatoskr-mock", None)
}

pub fn ping(socket: &Path) -> bool {
    let Ok(stream) = UnixStream::connect(socket) else {
        return false;
    };
    annall::done(
        stream.set_read_timeout(Some(Duration::from_millis(500))),
        "mod",
    );
    let mut c = Client {
        reader: BufReader::new(stream.try_clone().unwrap()),
        stream,
        seq: None,
    };
    if writeln!(c.stream, "{}", json!({"id": 0, "method": "ping"})).is_err() {
        return false;
    }
    for _ in 0..3 {
        match c.line() {
            Some(v) if v["id"] == 0 => return v["result"]["pid"].is_number(),
            Some(_) => {}
            None => return false,
        }
    }
    false
}

/// The end of a child's exec, as a state a test can wait for.  `Command::spawn` can return while the child is still
/// the forked copy of this test binary, so `/proc/PID/exe` names the test until the exec; the child holds a close-on-exec
/// end of a pipe, which closes at the exec. On Linux (7.2) the close-on-exec files close before `/proc/PID/exe` names the
/// new image (seen on 1 child in 6000-8000 when 8 threads spawn at once), so the wait then also waits for that.
pub struct ExecHandshake(
    std::io::PipeReader,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))] u32,
);

impl ExecHandshake {
    /// Spawn CMD; the handshake ends when the child has exec'd.
    pub fn spawn(cmd: &mut Command) -> std::io::Result<(std::process::Child, ExecHandshake)> {
        let (reader, writer) = std::io::pipe()?;
        let child = cmd.spawn(Io::Inherit, Io::Inherit, Io::Inherit)?;
        drop(writer);
        let pid = child.id();
        Ok((child, ExecHandshake(reader, pid)))
    }

    /// Block until the child has exec'd and `/proc/PID/exe` names its new image.
    pub fn wait(mut self) {
        let mut sink = Vec::new();
        std::io::Read::read_to_end(&mut self.0, &mut sink).unwrap();
        // past the exec's point of no return: the image change follows (the deadline only bounds a failure)
        #[cfg(target_os = "linux")]
        {
            let me = std::fs::read_link("/proc/self/exe").unwrap();
            skuld::wait_until("the child's /proc/PID/exe naming its new image", 10, || {
                (!std::fs::read_link(format!("/proc/{}/exe", self.1)).is_ok_and(|exe| exe == me))
                    .then_some(())
            });
        }
    }
}
