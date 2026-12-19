//! The runner link drills over real SSH to a real `sleipnir serve` in the fake fleet (`#[ignore = "fleet"]`,
//! test/runners/). Each row plays the hub with its real parts: the `OpensshTransport` (one master, three sessions),
//! the link session, the queue on a `runtime.db` of its own. It breaks the link the way the world does (a master told
//! `-O stop`, a connection frozen and then dead, `serve` stopped, the hub gone and back, a changed host key) and
//! proves the outcome from state: the job's attempts in `runtime.db`, the queue's rows, the runner's own log and
//! attempt record, and no key bytes on the runner. Time the hub must sit through (a 3-minute cut, a 5-minute suspend)
//! is the queue's clock moved on: the queue takes its time as a value, and nothing on the runner counts it.
//!
//! `test/runners/drills.sh` runs each row 5 times:
//!
//! ```text
//! cargo test -p ratatoskr --features fleet,test-hooks --test fleet_drills --no-run
//! cargo build -p sleipnir --features test-hooks --bin sleipnir --bin drgnx-key   # fleet.sh test shares these
//! cargo build -p ferja --target x86_64-unknown-linux-musl                     # the job's relay sidecar, copied to
//!                                                                  # target/debug/drgnx-px-x86_64-linux-musl
//! fleet.sh up --runners 2 --max-sessions 3
//! DRGNX_FLEET_TEST_BIN=<the test binary> fleet.sh test --test-threads=1 drill::
//! ```
//!
//! Every row is [C]: a real `serve` and the jobs it starts announce their state in frames, files and the hub's copy of
//! the log, and the row waits on that state with `skuld::wait_until_async`; a job that must stay running parks on a
//! FIFO in its container until the row writes to it. Every row asserts what the drills share: no `red`, `crash` or
//! `infra` verdict from the link, the attempt reattached by its nonce with the job's own verdict, the hub's log equal
//! to the runner's byte for byte, and at most 3 sessions on any one connection to the runner.
#![cfg(target_os = "linux")]

use forseti::{
    Expect, JobSpec, JobTrust, Kind, Lane, Priority, Range, RunnerTrust, WaitReason, Weight,
};
use ratatoskr::jobs_db;
use ratatoskr::runners::link::{LinkEvent, Session};
use ratatoskr::runners::local::{Admission, LocalRunner};
use ratatoskr::runners::queue::{
    self as rq, Outcome, Placement, Queue, QueueCfg, RemoteRunner, SendMode, Submit,
};
use ratatoskr::runners::ssh_config as generated;
use ratatoskr::runners::transport::{Channels, LinkError, OpensshTransport, Transport};
use ratatoskr::runners::{Remote, RunnerCfg};
use runstav::methods::runners::AuditKind;
use secrecy::SecretString;
use serde_json::{Value, json};
use sleipnir::proto::Frame;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedReceiver;

/// How long a row waits on any one announced state before it fails: a lost link takes 45 s to be called, a key 60 s.
const WAIT: u64 = 150;

/// The machine the rows' runners report to admission: idle, with room, on mains power (the host's power supplies may
/// show a battery, which a `workstation` runner would refuse jobs on).
const QUIET_MACHINE: &str = r#"{"psi": {"mem_some10": 0.0, "cpu_some10": 0.0, "io_full10": 0.0, "app_mem_some10": null},
"disk_free_gb": 100, "disk_total_gb": 200, "mem_available_mib": 8192, "on_ac": true}"#;

/// A job's log of several 1 MiB chunks, then `parked`, then it waits for the row (a FIFO), then `released`.
const PARK: &str = "head -c 2500000 /dev/zero | tr '\\0' x; echo; echo parked; mkfifo /tmp/gate; \
                    read x < /tmp/gate; echo released";

/// The relay sidecar's static binary in the runner bundle (the runners run this machine's architecture).
const PX: &str = if cfg!(target_arch = "aarch64") {
    "drgnx-px-aarch64-linux-musl"
} else {
    "drgnx-px-x86_64-linux-musl"
};

/// The name of the key the keyed rows give their job.
const KEY: &str = "DRILL_KEY";

/// The host a networked row's grant lists, and one it doesn't: neither resolves, so nothing leaves the fleet.
const LISTED: &str = "allowed.invalid:443";
const UNLISTED: &str = "unlisted.invalid:443";

/// `probe HOST:PORT`: a `CONNECT` through the job's proxy (`HTTPS_PROXY`'s port in the container), and its status
/// code, as one `net HOST:PORT CODE` line (an empty code when nothing answered in 20 s).
const NET_PROBE: &str = "probe() { c=$({ printf 'CONNECT %s HTTP/1.1\\r\\nHost: %s\\r\\n\\r\\n' \"$1\" \"$1\" >&3; \
                         read -r -t 20 v c rest <&3; printf %s \"$c\"; } 3<>/dev/tcp/127.0.0.1/3128 2>/dev/null \
                         | tr -d '\\r'); echo \"net $1 $c\"; }; ";

/// `st FILE`: a process's `Name`, `PPid` and `Uid` from its status file, into `n`, `pp` and `u`.
const ST: &str = "st() { n= pp= u=; { while read -r k v rest; do case $k in Name:) n=$v;; PPid:) pp=$v;; \
                  Uid:) u=$v;; esac; done < \"$1\"; } 2>/dev/null; }\n";

/// Each `sshd*` process of this user but the one serving this script, and how many processes it started (the
/// sessions open on that connection): one `PID COUNT` line each.
const SESSIONS: &str = "me=$(id -u); self=; p=$$
while [ \"$p\" -gt 1 ]; do st /proc/$p/status; case $n in sshd*) self=$p; break;; esac; p=${pp:-1}; done
L=$(for s in /proc/[0-9]*/status; do st \"$s\"; q=${s#/proc/}; echo \"${q%/status} ${pp:-0} ${u:-x} ${n:-x}\"; done)
printf '%s\\n' \"$L\" | while read -r p pp u n; do
  case $n in sshd*) ;; *) continue;; esac
  [ \"$u\" = \"$me\" ] && [ \"$p\" != \"$self\" ] || continue
  c=$(printf '%s\\n' \"$L\" | while read -r a b rest; do [ \"$b\" = \"$p\" ] && echo x; done | wc -l)
  echo \"$p $c\"
done";

/// The `serve` processes of ROOT and the `sshd*` process of the connection each runs on: one `SERVE SSHD` line each.
const SERVE_PIDS: &str = "for c in /proc/[0-9]*/cmdline; do
  a=$(tr '\\0' ' ' < \"$c\" 2>/dev/null) || continue
  case $a in \"ROOT/bin/test/sleipnir serve --root ROOT \"*) ;; *) continue;; esac
  p=${c#/proc/}; p=${p%/cmdline}; s=$p
  while [ \"$s\" -gt 1 ]; do st /proc/$s/status; case $n in sshd*) echo \"$p $s\"; break;; esac; s=${pp:-1}; done
done";

fn ssh_config() -> String {
    format!("{}/.ssh/config", stig::var(stig::HOME_VAR).unwrap())
}

/// Set only in the child of a row: the fleet's own HOME (the row's is its own folder).
const FLEET_HOME: &str = "DRGNX_TEST_DRILL_FLEET_HOME";

/// Runs the row in a child of this binary whose HOME is a folder of its own: a process never changes its own
/// environment. True in the child (the row goes on); in the parent it starts the child with the whole environment of
/// the harness but HOME, waits for it, fails with the child's output when it failed, and is false (the row is done).
/// `row_in_own_home!()` is its call with the row's name, from its function.
fn run_in_own_home(test: &str) -> bool {
    if stig::var_os(FLEET_HOME).is_some() {
        return true;
    }
    let fleet_home = stig::var_os(stig::HOME_VAR).unwrap();
    let home = tempfile::tempdir().unwrap();
    let ssh = home.path().join(".ssh");
    saman::entry(|b| {
        assert!(
            eitri::fs::present(b, Path::new("/run/.containerenv"))
                && fleet_home.to_string_lossy().contains("/fleet/"),
            "the drills run only in a fleet's harness container (fleet.sh test)"
        );
        eitri::fs::create_dir_all(b, &ssh)
    })
    .unwrap()
    .unwrap();
    let run = raun::proc::rerun_test_inheriting(
        test,
        true,
        &[
            (stig::HOME_VAR, home.path().as_os_str()),
            (FLEET_HOME, fleet_home.as_os_str()),
        ],
    )
    .unwrap();
    assert!(
        run.status.success(),
        "{test} failed in its child:\n{}",
        run.output
    );
    false
}

/// The name of the test function that holds the call, as the harness lists it (the crate's own name left off).
macro_rules! row_in_own_home {
    () => {{
        fn here() {}
        let full = std::any::type_name_of_val(&here);
        let name = full
            .strip_suffix("::here")
            .and_then(|n| n.split_once("::"))
            .map_or(full, |(_, rest)| rest);
        run_in_own_home(name)
    }};
}

fn ssh(b: &saman::Blocking, runner: &str, script: &str) -> ratatoskr::proc::Output {
    ratatoskr::proc::Command::new("ssh")
        .args(["-F", &ssh_config(), "-o", "BatchMode=yes", runner])
        .arg(script)
        .output(b)
        .expect("ssh")
}

/// SCRIPT's stdout on RUNNER, over a connection of its own; panics when it fails.
fn sh_bytes(b: &saman::Blocking, runner: &str, script: &str) -> Vec<u8> {
    let out = ssh(b, runner, script);
    assert!(
        out.status.success(),
        "{runner}: {script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn sh(b: &saman::Blocking, runner: &str, script: &str) -> String {
    String::from_utf8_lossy(&sh_bytes(b, runner, script))
        .trim()
        .to_string()
}

/// The wall clock as the queue takes it: a value, never waited on.
fn now() -> u64 {
    skuld::host_now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A throwaway key value no other row or run shares: `drk-` and 32 hex digits.
fn throwaway() -> String {
    let word = || {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(now());
        h.finish()
    };
    format!("drk-{:016x}{:016x}", word(), word())
}

/// The row's own ssh config in its own home (HOME of the row's process, [`run_in_own_home`]; the generated config's
/// `Include ~/.ssh/config` and the rows' own ssh read it): the fleet's ssh config with the row's own known hosts first
/// (KNOWN_HOSTS, a copy of the fleet's), so a row may change them.
fn write_own_ssh_config(b: &saman::Blocking, known_hosts: &Path) {
    let fleet_home = PathBuf::from(stig::var_os(FLEET_HOME).expect("the row runs in its own home"));
    let base = eitri::fs::read_to_string(b, fleet_home.join(".ssh/config")).unwrap();
    eitri::fs::copy(b, fleet_home.join(".ssh/known_hosts"), known_hosts).unwrap();
    let ssh = PathBuf::from(stig::var_os(stig::HOME_VAR).unwrap()).join(".ssh");
    eitri::fs::create_dir_all(b, &ssh).unwrap();
    let mut text = String::new();
    for h in ["r1", "r2"] {
        text.push_str(&format!(
            "Host {h}\n  UserKnownHostsFile {}\n",
            known_hosts.display()
        ));
    }
    eitri::fs::write(b, ssh.join("config"), format!("{text}{base}")).unwrap();
}

/// A fresh runner root at ~/NAME on RUNNER: the shared `sleipnir`, `drgnx-key` and relay sidecar as bundle `test`,
/// and the quiet machine.
fn root(b2: &saman::Blocking, runner: &str, name: &str) -> String {
    let share =
        stig::var("DRGNX_FLEET_SHARE").expect("DRGNX_FLEET_SHARE: run through fleet.sh test");
    for b in ["sleipnir", "drgnx-key", PX] {
        assert!(
            eitri::fs::present(b2, PathBuf::from(&share).join(b)),
            "fleet.sh test puts {b} in the share"
        );
    }
    let home = sh(b2, runner, "echo $HOME");
    let root = format!("{home}/{name}");
    sh(
        b2,
        runner,
        &format!(
            "rm -rf {root} && mkdir -p {root}/bin/test && cp /fleet/share/sleipnir /fleet/share/drgnx-key \
             /fleet/share/{PX} {root}/bin/test/ && printf %s '{QUIET_MACHINE}' > {root}/test-machine.json"
        ),
    );
    root
}

/// The fake runner's base image, by digest.
fn image(b: &saman::Blocking, runner: &str) -> String {
    let d = sh(
        b,
        runner,
        "podman image inspect registry.fedoraproject.org/fedora:45 --format '{{.Digest}}'",
    );
    format!("registry.fedoraproject.org/fedora@{d}")
}

/// One of the job's attempts as `runtime.db` keeps it: its number, nonce and state.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Kept {
    attempt: u32,
    nonce: String,
    state: String,
}

/// A hub for one row: the transport, a queue on `runtime.db` in a folder of its own whose one local slot a job holds,
/// and one runner.
struct Drill {
    runner: String,
    root: String,
    prefix: String,
    hub: String,
    profile: &'static str,
    img: String,
    dir: tempfile::TempDir,
    t: Arc<OpensshTransport>,
    q: ratatoskr::runners::queue::TestQueue,
    events: UnboundedReceiver<LinkEvent>,
    outcomes: Vec<Outcome>,
    lost: Vec<String>,
    clocks: usize,
    /// How far the queue's clock is ahead of the wall clock: the time the row says has passed.
    jump: u64,
    told: Arc<Mutex<Vec<(String, Value)>>>,
    /// The most sessions seen on one connection to the runner.
    sessions_max: usize,
    /// A set of jobs (the throughput row) meets the machine full as well as the gap between starts: the queue offers
    /// the job again, so those refusals are let through.
    a_set: bool,
    /// The row sends trees to the runner (see `in_the_queue_thread`).
    sends_trees: bool,
    /// The opt-in container features the runner's `serve` is told it may give (`--feature PROJECT:FEATURE`).
    features: Vec<String>,
}

impl Drill {
    /// A hub named NAME (its prefix and id) on RUNNER, whose `serve` runs with PROFILE.
    fn new(b: &saman::Blocking, name: &str, runner: &str, profile: &'static str) -> Drill {
        let dir = tempfile::tempdir().unwrap();
        write_own_ssh_config(b, &dir.path().join("known_hosts"));
        let root = root(b, runner, &format!("dr-{name}"));
        let img = image(b, runner);
        for d in ["exec", "run", "hub"] {
            eitri::fs::create_dir_all(b, dir.path().join(d)).unwrap();
        }
        let t = Arc::new(OpensshTransport::for_fleet_row(dir.path().join("run")));
        let (q, events) = Self::queue(b, dir.path(), &format!("hub-{name}"));
        let told = Arc::new(Mutex::new(vec![]));
        let to = told.clone();
        q.keys()
            .set_tell(move |e, d| saman::lock(&to).push((e.to_string(), d)));
        Drill {
            runner: runner.into(),
            root,
            prefix: format!("dr-{name}"),
            hub: format!("hub-{name}"),
            profile,
            img,
            dir,
            t,
            q,
            events,
            outcomes: vec![],
            lost: vec![],
            clocks: 0,
            jump: 0,
            told,
            sessions_max: 0,
            a_set: false,
            sends_trees: false,
            features: vec![],
        }
    }

    fn queue(
        b: &saman::Blocking,
        dir: &Path,
        hub: &str,
    ) -> (
        ratatoskr::runners::queue::TestQueue,
        UnboundedReceiver<LinkEvent>,
    ) {
        let (q, events) = Queue::for_test(
            b,
            QueueCfg {
                hub_id: hub.into(),
                exec_root: dir.join("exec"),
                local: LocalRunner::new(b, Admission::Fixed(1), dir),
                store: dir.join("jobs.db"),
            },
        );
        q.adopt_on_owner("xbusy", Priority::P1, now());
        (q, events)
    }

    /// The queue's time: the wall clock and what the row moved it on.
    fn now(&self) -> u64 {
        now() + self.jump
    }

    /// How the hub reaches the runner: `serve` on the control session, `cat` holding the bulk ones (the registry's).
    fn cfg(&self) -> RunnerCfg {
        let mut control = vec![
            format!("{}/bin/test/sleipnir", self.root),
            "serve".into(),
            "--root".into(),
            self.root.clone(),
            "--prefix".into(),
            self.prefix.clone(),
            "--hub-id".into(),
            self.hub.clone(),
        ];
        for f in &self.features {
            control.extend(["--feature".to_string(), f.clone()]);
        }
        RunnerCfg {
            name: self.runner.clone(),
            host: self.runner.clone(),
            linger: true,
            cloud: None,
            pinned: vec![],
            remote: Remote {
                control,
                bulk_in: vec!["cat".into()],
                bulk_out: vec!["cat".into()],
            },
        }
    }

    async fn open(&self) -> Result<Channels, LinkError> {
        self.t.open(&self.cfg()).await
    }

    /// The first link: the runner added to the queue, which says `hello`.
    async fn link(&mut self) {
        let channels = self.open().await.expect("the transport opens the runner");
        let s = Session::start(&self.runner, channels, self.q.route(), self.q.link_events());
        self.q.add_runner_on_owner(self.remote(), s);
        self.ready().await;
    }

    /// The runner as the registry gives it to the queue.
    /// The role the drill's `profile` word names: the hub sends it in the `machine` frame before each `hello`.
    fn role(&self) -> forseti::MachineRole {
        match self.profile {
            "workstation" => forseti::MachineRole::Shared,
            _ => forseti::MachineRole::Dedicated,
        }
    }

    fn remote(&self) -> RemoteRunner {
        RemoteRunner {
            os: Default::default(),
            name: self.runner.clone(),
            trust: RunnerTrust::Mine,
            arch: std::env::consts::ARCH.into(),
            accept: forseti::Accept::All,
            grace_s: 600,
            image: Some(self.img.clone()),
            role: self.role(),
        }
    }

    /// The hub's session ends (as before every new link); returns once the runner's `serve` of it is gone.
    async fn unlink(&mut self, b: &saman::Blocking) {
        if let Some(s) = self.q.session_on_owner(&self.runner) {
            s.close().await;
        }
        self.serve_gone(b).await;
    }

    /// A new link on the runner the queue knows (a redial): it says `hello`, and the runner lists its attempts.
    async fn relink(&mut self) {
        let channels = self
            .open()
            .await
            .expect("the transport opens the runner again");
        let s = Session::start(&self.runner, channels, self.q.route(), self.q.link_events());
        assert!(self.q.set_session_on_owner(&self.runner, s));
        self.ready().await;
    }

    /// Drains the link's events into the queue at its time and ticks it once.
    fn pump(&mut self) {
        while let Ok(ev) = self.events.try_recv() {
            let ev = match ev {
                // the session reads the skew on the wall clock of both ends, which the row's jump never moves
                ev @ LinkEvent::Clock { .. } => {
                    self.clocks += 1;
                    ev
                }
                LinkEvent::Lost { runner, why } => {
                    self.lost.push(why.clone());
                    LinkEvent::Lost { runner, why }
                }
                // a row's job (`x…`, never a health check's canary) refused is offered again at the next tick, every
                // poll here: say why at once instead. The gap between two starts on a machine is the one refusal a
                // set of jobs meets by design (and the machine full, in the throughput row): the queue offers the job
                // again when it is over
                LinkEvent::Frame {
                    frame: Frame::Refuse { r, why, reason },
                    ..
                } if r.job.starts_with('x')
                    && !matches!(reason, Some(WaitReason::Gap { .. }))
                    && !(self.a_set && matches!(reason, Some(WaitReason::Threads))) =>
                {
                    panic!("{}: the runner refused it: {why}", r.job)
                }
                e => e,
            };
            let at = self.now();
            let out = self.in_the_queue_thread(move |q| q.on_link(ev, at));
            self.outcomes.extend(out);
        }
        let at = self.now();
        let out = self.in_the_queue_thread(move |q| q.tick(at).outcomes);
        self.outcomes.extend(out);
    }

    /// F on the queue. A row that sends a tree (`inputs`) has the queue build its bundle with git, which starts a
    /// runtime of its own: F then runs on a thread outside this one's runtime, as the hub's own callers run it.
    /// The wait holds this worker, with no token: the drill's rows are async, and the queue's thread answers at once.
    fn in_the_queue_thread(
        &self,
        f: impl FnOnce(Arc<Queue>) -> Vec<Outcome> + Send + 'static,
    ) -> Vec<Outcome> {
        let q = self.q.clone();
        if !self.sends_trees {
            return f(q);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = saman::spawn_thread("drill-queue", move |_b| {
            saman::delivered(tx.send(f(q)), "the queue's outcomes");
        })
        .expect("a thread for the queue");
        let out = saman::recv_held(&rx).expect("the queue's thread");
        drop(thread);
        out
    }

    /// Pumps the queue until CHECK (on the queue, its outcomes so far and the losses heard) gives a value.
    async fn drive<T>(
        &mut self,
        what: &str,
        mut check: impl FnMut(&Queue, &[Outcome], &[String]) -> Option<T>,
    ) -> T {
        skuld::wait_until_async(what, WAIT, || {
            self.pump();
            std::future::ready(check(&self.q, &self.outcomes, &self.lost))
        })
        .await
    }

    async fn ready(&mut self) {
        let r = self.runner.clone();
        self.drive(&format!("{r} ready"), |q, _, _| {
            q.runner_on_owner(&r)
                .filter(|x| x.state.is_ready())
                .map(|_| ())
        })
        .await;
    }

    /// Job ID running SCRIPT in the runner's image, restartable, with the keys KEYS.
    fn job(&self, id: &str, script: &str, keys: &[&str]) -> Submit {
        let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
        let spec = JobSpec {
            name: id.into(),
            kind: Kind::Test,
            weight: Weight::Light,
            suite: None,
            tree: PathBuf::from("/src/p"),
            cwd: PathBuf::from("."),
            command: vec!["sh".into(), "-c".into(), script.into()],
            select: None,
            needs: vec![],
            inputs_extra: vec![],
            inputs_outside: vec![],
            features: vec![],
            cores: Range { min: 1, max: 1 },
            mem_mib: Range { min: 64, max: 256 },
            disk_gib: 0,
            timeout_s: 900,
            restartable: true,
            writes_tree: false,
            priority: None,
            for_user: None,
            gate: None,
            expect: Expect::default(),
            outputs: vec![],
            state: vec![],
            on: None,
            lane: Lane::Work,
            fresh: false,
            stop_on_red: false,
            project: "p".into(),
            role: Default::default(),
            trust: if keys.is_empty() {
                JobTrust::Private
            } else {
                JobTrust::PrivateKeys
            },
            keys: keys.clone(),
            local_only: false,
            writes: vec![],
            derived: Default::default(),
            artifacts: Default::default(),
            os: Default::default(),
        };
        Submit {
            id: id.into(),
            session: Some("s1".into()),
            own: Priority::P3,
            spec,
            place: Placement {
                send: SendMode::All,
                image: Some(self.img.clone()),
                keys,
                ..Placement::default()
            },
            pending: Value::Null,
            inputs: None,
        }
    }

    fn submit(&self, s: Submit) {
        let at = self.now();
        self.in_the_queue_thread(move |q| {
            q.submit_on_owner(s, at);
            vec![]
        });
    }

    fn hold(&self, b: &saman::Blocking, value: &str) {
        self.q.take_keys_on_owner(
            b,
            [(KEY.to_string(), SecretString::from(value.to_string()))],
            self.now(),
        );
    }

    /// The hub's copy of job ID's log.
    fn hub_log(&self, b: &saman::Blocking, id: &str) -> Vec<u8> {
        eitri::fs::read(b, self.dir.path().join("exec").join(id).join("log")).unwrap_or_default()
    }

    /// Waits until the hub's copy of ID's log shows its job parked.
    async fn parked(&mut self, b: &saman::Blocking, id: &str) {
        let path = self.dir.path().join("exec").join(id).join("log");
        self.drive(&format!("{id} parked"), |_, _, _| {
            eitri::fs::read(b, &path)
                .ok()
                .filter(|l| l.windows(7).any(|w| w == b"parked\n"))
                .map(|_| ())
        })
        .await;
    }

    /// Lets ID's job go on from its FIFO.
    fn release(&self, b: &saman::Blocking, id: &str) {
        sh(
            b,
            &self.runner,
            &format!(
                "podman exec {}-{id} sh -c 'echo go > /tmp/gate'",
                self.prefix
            ),
        );
    }

    /// The runner's own log of ID's attempt ATTEMPT, read once its result is written and before the hub has it (the
    /// queue's `done` lets the runner remove the folder, and the queue is not pumped meanwhile).
    async fn runner_log(&self, b: &saman::Blocking, id: &str, attempt: u32) -> Vec<u8> {
        let dir = format!("{}/jobs/{id}.{attempt}", self.root);
        let runner = self.runner.clone();
        let test = format!("test -e {dir}/result.json");
        skuld::wait_until_async(&format!("{id}'s result on the runner"), WAIT, || {
            std::future::ready(ssh(b, &runner, &test).status.success().then_some(()))
        })
        .await;
        sh_bytes(b, &self.runner, &format!("cat {dir}/log"))
    }

    /// The runner's own record of ID's attempt ATTEMPT: its nonce.
    fn runner_nonce(&self, b: &saman::Blocking, id: &str, attempt: u32) -> String {
        let meta: Value = serde_json::from_str(&sh(
            b,
            &self.runner,
            &format!("cat {}/jobs/{id}.{attempt}/attempt.json", self.root),
        ))
        .unwrap();
        meta["r"]["nonce"].as_str().unwrap_or_default().to_string()
    }

    /// ID's verdict, once its runner sent it: the attempt and the result.
    async fn done(&mut self, id: &str) -> (u32, Value) {
        let id = id.to_string();
        self.drive(&format!("{id}'s result"), |_, o, _| {
            o.iter().find_map(|o| match o {
                Outcome::Done {
                    id: x,
                    attempt,
                    result,
                    ..
                } if *x == id => Some((*attempt, result.clone())),
                _ => None,
            })
        })
        .await
    }

    /// Job ID's attempts as `runtime.db` holds them now.
    async fn kept(&self, b: &saman::Blocking, id: &str) -> Vec<Kept> {
        self.q.flush().await;
        kept(b, self.dir.path(), id)
    }

    /// Pumps the queue until `runtime.db` says ID has exactly one attempt and it is in STATE.
    async fn kept_as(&mut self, b: &saman::Blocking, id: &str, state: &str) -> Kept {
        let what = format!("{id}'s one attempt {state} in runtime.db");
        skuld::wait_until_async(&what, WAIT, || {
            self.pump();
            let (q, dir, id, state) = (
                self.q.clone(),
                self.dir.path().to_path_buf(),
                id.to_string(),
                state.to_string(),
            );
            async move {
                q.flush().await;
                let k = kept(b, &dir, &id);
                (k.len() == 1 && k[0].state == state).then(|| k[0].clone())
            }
        })
        .await
    }

    /// The sessions open on each connection to the runner now; the most is kept for the row's end.
    fn sessions(&mut self, b: &saman::Blocking) -> usize {
        let out = sh(b, &self.runner, &format!("{ST}{SESSIONS}"));
        let most = out
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1)?.parse::<usize>().ok())
            .max()
            .unwrap_or(0);
        self.sessions_max = self.sessions_max.max(most);
        most
    }

    /// The runner's `serve` processes of this row's root, each with the `sshd` process of its connection.
    fn serve_pids(&self, b: &saman::Blocking) -> Vec<(u32, u32)> {
        sh(
            b,
            &self.runner,
            &format!("{ST}{}", SERVE_PIDS.replace("ROOT", &self.root)),
        )
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace().map(|x| x.parse::<u32>().ok());
            Some((w.next()??, w.next()??))
        })
        .collect()
    }

    /// The one `serve` of this row, and its connection's `sshd`.
    fn the_serve(&self, b: &saman::Blocking) -> (u32, u32) {
        let p = self.serve_pids(b);
        assert_eq!(p.len(), 1, "one serve of {}: {p:?}", self.root);
        p[0]
    }

    /// Returns once no `serve` of this row's root runs on the runner.
    async fn serve_gone(&self, b: &saman::Blocking) {
        skuld::wait_until_async("the old serve gone", WAIT, || {
            std::future::ready(self.serve_pids(b).is_empty().then_some(()))
        })
        .await;
    }

    /// The folders of the masters the transport made for the runner.
    fn masters(&self, b: &saman::Blocking) -> Vec<PathBuf> {
        let d = generated::dir(&self.dir.path().join("run"), &self.runner);
        let mut v: Vec<PathBuf> = eitri::fs::read_dir(b, d)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with(".ssh-connection"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// No file under the runner's root or `/tmp` holds the key's VALUE.
    fn no_key_bytes(&self, b: &saman::Blocking, value: &str) {
        // a fixed string, so the value is no pattern; grep's status 1 (nothing found) is what the row wants
        let found = sh(
            b,
            &self.runner,
            &format!(
                "grep -rlF -- '{value}' {} /tmp 2>/dev/null; true",
                self.root
            ),
        );
        assert_eq!(found, "", "a key's bytes stayed on the runner");
    }

    /// What every drill asserts at its end, for job ID, whose runner's log was THEIRS: one verdict, the job's own
    /// (`Pass`, from attempt 1, the one placed); nothing else ended; the hub's copy of the log equals the runner's byte
    /// for byte; never more than 3 sessions on a connection; and no strike for the runner.
    fn the_jobs_own_verdict(
        &mut self,
        b2: &saman::Blocking,
        id: &str,
        attempt: u32,
        result: &Value,
        theirs: &[u8],
    ) {
        assert_eq!(
            (attempt, &result["verdict"]),
            (1, &json!("Pass")),
            "{result}"
        );
        let ended: Vec<&Outcome> = self
            .outcomes
            .iter()
            .filter(|o| match o {
                Outcome::Done { id: x, .. }
                | Outcome::Lost { id: x }
                | Outcome::Late { id: x, .. } => x == id,
                Outcome::Freeze { .. } | Outcome::Kill { .. } => false,
            })
            .collect();
        assert_eq!(ended.len(), 1, "one ending for {id}: {ended:?}");
        let ours = self.hub_log(b2, id);
        let tail =
            |b: &[u8]| String::from_utf8_lossy(&b[b.len().saturating_sub(300)..]).into_owned();
        // the job's own end (podman may add a line of its own after it)
        assert!(
            theirs.windows(9).any(|w| w == b"released\n"),
            "the runner's log holds the job's end: {:?}",
            tail(theirs)
        );
        assert!(
            ours == theirs,
            "the hub's copy ({} bytes, ending {:?}) differs from the runner's ({} bytes, ending {:?})",
            ours.len(),
            tail(&ours),
            theirs.len(),
            tail(theirs)
        );
        self.sessions(b2);
        assert!(
            (1..=3).contains(&self.sessions_max),
            "sessions on one connection: at most {}",
            self.sessions_max
        );
        let r = self.q.runner_on_owner(&self.runner).unwrap();
        assert_eq!(r.strikes, 0, "{r:?}");
    }

    /// The row's end: the link closed, the master stopped, the queue (and its store) shut.
    async fn end(mut self, b: &saman::Blocking) {
        self.unlink(b).await;
        self.t.stop(&self.runner).await;
        self.q.end_off_runtime().await;
    }
}

/// Job ID's attempts in the `jobs.db` of the hub folder under DIR (the job store's `attempt` table), read on a
/// read-only connection of its own.
fn kept(b: &saman::Blocking, dir: &Path, id: &str) -> Vec<Kept> {
    let file = urdr::open_store(
        b,
        &urdr::StoreSpec {
            path: dir.join("jobs.db"),
            mode: urdr::Mode::ReadOnly,
            schema: Some(&jobs_db::SCHEMA),
        },
    )
    .unwrap();
    let mut st = file
        .prepare(
            "select n, json_extract(body, '$.nonce'), json_extract(body, '$.state.state') from attempt \
             where job = ?1 order by n",
        )
        .unwrap();
    st.query_map([id], |r| {
        Ok(Kept {
            attempt: r.get::<_, i64>(0)? as u32,
            nonce: r.get::<_, String>(1)?,
            state: r.get::<_, String>(2)?,
        })
    })
    .unwrap()
    .collect::<Result<Vec<_>, _>>()
    .unwrap()
}

/// How often a key was sent for job ID, by the queue's audit.
fn sent(q: &Queue, id: &str) -> usize {
    q.keys()
        .audit(Some(id), Some(KEY))
        .iter()
        .filter(|a| a.kind == AuditKind::Sent)
        .count()
}

mod drill {
    use super::*;

    /// [C] `-O stop` on the hub's master (a second hub replacing it, or the user): the master stops listening and
    /// its sessions run on, so the link stays up; the hub's next link dials a new master, and the job, running all
    /// along, reattaches by its nonce and ends with its own verdict.
    #[test]
    #[ignore = "fleet"]
    fn o_stop_on_the_master() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "ostop", "r1", "dedicated");
                d.link().await;
                d.submit(d.job("xostop", PARK, &[]));
                d.parked(b, "xostop").await;
                d.sessions(b);
                let before = d.masters(b);
                assert_eq!(before.len(), 1, "{before:?}");
                let config = generated::path(&d.dir.path().join("run"), "r1");
                let stop = ratatoskr::proc::Command::new("ssh")
                    .arg("-F")
                    .arg(&config)
                    .arg("-o")
                    .arg(format!(
                        "ControlPath={}",
                        before[0].join("master").display()
                    ))
                    .args(["-O", "stop", "r1"])
                    .output_async()
                    .await
                    .unwrap();
                assert!(stop.status.success(), "-O stop: {stop:?}");
                // the old master's sessions still carry the link: the runner's next ping comes through it
                let target = d.clocks + 1;
                skuld::wait_until_async("a ping after -O stop", WAIT, || {
                    d.pump();
                    std::future::ready((d.clocks >= target).then_some(()))
                })
                .await;
                assert!(d.lost.is_empty(), "the link was lost: {:?}", d.lost);
                assert!(d.q.runner_on_owner("r1").unwrap().state.is_ready());
                d.sessions(b);
                // the hub's next link: the stopped master answers no `-O check`, so a new one is dialed
                d.unlink(b).await;
                d.relink().await;
                let after = d.masters(b);
                assert_eq!(after.len(), 1, "{after:?}");
                assert_ne!(before, after, "a new master");
                let k = d.kept_as(b, "xostop", "running").await;
                assert_eq!(k.attempt, 1);
                assert_eq!(
                    k.nonce,
                    d.runner_nonce(b, "xostop", 1),
                    "reattached by its nonce"
                );
                d.sessions(b);
                d.release(b, "xostop");
                let theirs = d.runner_log(b, "xostop", 1).await;
                let (attempt, result) = d.done("xostop").await;
                d.the_jobs_own_verdict(b, "xostop", attempt, &result, &theirs);
                assert!(d.lost.is_empty(), "{:?}", d.lost);
                d.end(b).await;
            })
        })
        .unwrap()
    }

    /// [C] The network cut for 3 minutes under a keyed job with a network grant: the hub's connection to the runner
    /// freezes (its `sshd` stopped), the hub calls the link lost after 45 s without a frame and detaches the attempt,
    /// never a verdict; 3 minutes pass on the queue's clock and the grace (600 s, the runner lingers) holds; the dead
    /// connection goes and the hub dials again. The job's helper kept its key and its proxy through it: the job ends
    /// with its own verdict, its key was sent once and no file on the runner holds it, and before and after the cut its
    /// proxy refuses a host the grant doesn't list (403) and lets one it lists through.
    #[test]
    #[ignore = "fleet"]
    fn network_cut_3_minutes_with_a_keyed_job() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "cut", "r1", "dedicated");
                let v = throwaway();
                d.link().await;
                d.hold(b, &v);
                let probes = format!("{NET_PROBE}probe {UNLISTED}; probe {LISTED}");
                let script =
                    format!("test -n \"${KEY}\" && echo keyed; {probes}; {PARK}; {probes}");
                let mut job = d.job("xcut", &script, &[KEY]);
                job.place.net_hosts = vec![LISTED.into()];
                d.submit(job);
                d.parked(b, "xcut").await;
                assert_eq!(sent(&d.q, "xcut"), 1);
                d.sessions(b);
                let (_, sshd) = d.the_serve(b);
                sh(b, "r1", &format!("kill -STOP {sshd}"));
                let why = d
                    .drive("the link lost", |_, _, lost| lost.first().cloned())
                    .await;
                assert!(why.contains("no frame for 45 s"), "{why}");
                // 3 minutes of the cut on the queue's clock
                d.jump += 180;
                d.pump();
                let k = d.kept(b, "xcut").await;
                assert_eq!(k.len(), 1, "{k:?}");
                assert_eq!((k[0].attempt, k[0].state.as_str()), (1, "detached"));
                let row = d.q.row_on_owner("xcut").unwrap();
                assert_eq!((row.machine.as_deref(), row.attempt), (Some("r1"), Some(1)));
                assert!(d.outcomes.is_empty(), "{:?}", d.outcomes);
                // the cut ends: the frozen connection is dead by now (ssh's keep-alive gave up on it), the hub dials again
                if let Some(s) = d.q.session_on_owner("r1") {
                    s.close().await;
                }
                sh(b, "r1", &format!("kill -KILL {sshd}"));
                d.serve_gone(b).await;
                d.relink().await;
                let k = d.kept_as(b, "xcut", "running").await;
                assert_eq!(
                    k.nonce,
                    d.runner_nonce(b, "xcut", 1),
                    "reattached by its nonce"
                );
                d.sessions(b);
                d.release(b, "xcut");
                let theirs = d.runner_log(b, "xcut", 1).await;
                let (attempt, result) = d.done("xcut").await;
                d.the_jobs_own_verdict(b, "xcut", attempt, &result, &theirs);
                assert!(theirs.starts_with(b"keyed\n"), "the job had its key");
                // the proxy's answers, before the cut and after it
                let log = String::from_utf8_lossy(&theirs);
                let answers = |target: &str| -> Vec<String> {
                    let line = format!("net {target} ");
                    log.lines()
                        .filter_map(|l| l.strip_prefix(line.as_str()).map(String::from))
                        .collect()
                };
                assert_eq!(
                    answers(UNLISTED),
                    ["403", "403"],
                    "an unlisted host is refused"
                );
                let listed = answers(LISTED);
                assert_eq!(listed.len(), 2, "{listed:?}");
                assert!(
                    listed.iter().all(|c| !c.is_empty() && c != "403"),
                    "a listed host passes the allow-list: {listed:?}"
                );
                assert_eq!(sent(&d.q, "xcut"), 1, "its key was sent once");
                assert_eq!(d.lost.len(), 1, "{:?}", d.lost);
                d.no_key_bytes(b, &v);
                d.end(b).await;
            })
        })
        .unwrap()
    }

    /// [C] `serve` stopped for 5 minutes (a suspend): the hub calls the link lost after 45 s without a frame; 5
    /// minutes pass on the queue's clock within the grace; `serve` goes on, finds its channel closed and ends; the
    /// hub dials again and the job reattaches.
    #[test]
    #[ignore = "fleet"]
    fn serve_sigstopped_5_minutes() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "suspend", "r1", "dedicated");
                d.link().await;
                d.submit(d.job("xsusp", PARK, &[]));
                d.parked(b, "xsusp").await;
                d.sessions(b);
                let (serve, _) = d.the_serve(b);
                sh(b, "r1", &format!("kill -STOP {serve}"));
                let why = d
                    .drive("the link lost", |_, _, lost| lost.first().cloned())
                    .await;
                assert!(why.contains("no frame for 45 s"), "{why}");
                d.jump += 300;
                d.pump();
                let k = d.kept(b, "xsusp").await;
                assert_eq!(k.len(), 1, "{k:?}");
                assert_eq!((k[0].attempt, k[0].state.as_str()), (1, "detached"));
                assert!(d.outcomes.is_empty(), "{:?}", d.outcomes);
                // the machine wakes: the hub has closed the old link, so `serve` finds its channel ended
                if let Some(s) = d.q.session_on_owner("r1") {
                    s.close().await;
                }
                sh(b, "r1", &format!("kill -CONT {serve}"));
                d.serve_gone(b).await;
                d.relink().await;
                let k = d.kept_as(b, "xsusp", "running").await;
                assert_eq!(
                    k.nonce,
                    d.runner_nonce(b, "xsusp", 1),
                    "reattached by its nonce"
                );
                d.sessions(b);
                d.release(b, "xsusp");
                let theirs = d.runner_log(b, "xsusp", 1).await;
                let (attempt, result) = d.done("xsusp").await;
                d.the_jobs_own_verdict(b, "xsusp", attempt, &result, &theirs);
                assert_eq!(d.lost.len(), 1, "{:?}", d.lost);
                d.end(b).await;
            })
        })
        .unwrap()
    }

    /// The hub stops (its queue, links and store) with a keyed job running, and starts again: a new transport resumes
    /// the master the old one left, the queue comes back from `runtime.db`, the runner lists the attempt at its
    /// `hello`. With EDITOR, the editor gives the keys back as it connects; without it, the hub asks for them
    /// (`runners/need-keys`) and the job's log and result wait, then come once the keys are given.
    async fn restart(b: &saman::Blocking, name: &str, editor: bool) {
        let mut d = Drill::new(b, name, "r1", "dedicated");
        let v = throwaway();
        let id = format!("x{name}");
        d.link().await;
        d.hold(b, &v);
        let script = format!("test -n \"${KEY}\" && echo keyed; {PARK}");
        d.submit(d.job(&id, &script, &[KEY]));
        d.parked(b, &id).await;
        assert_eq!(sent(&d.q, &id), 1);
        let k = d.kept(b, &id).await;
        // started: `runtime.db` says so before the hub stops
        assert_eq!(k.len(), 1, "{k:?}");
        assert_eq!(k[0].state, "running", "{k:?}");
        d.sessions(b);
        // the hub stops: its link ends, its queue goes, its store shuts; the transport leaves the master for the next
        d.unlink(b).await;
        d.q.flush().await;
        d.q.end_off_runtime().await;
        let masters = d.masters(b);
        d.t = Arc::new(OpensshTransport::for_fleet_row(d.dir.path().join("run")));
        // the hub starts again on the same folders
        let (q, events) = Drill::queue(b, d.dir.path(), &d.hub);
        // the job store kept it, with its attempt
        let kept = q.job_on_owner(&id);
        assert!(
            kept.as_ref().is_some_and(|j| j.attempt == 1),
            "the job kept: {kept:?}"
        );
        let to = d.told.clone();
        q.keys()
            .set_tell(move |e, data| saman::lock(&to).push((e.to_string(), data)));
        // its restart story, from the store alone: nothing here ran, the attempt on r1 is detached until its hello
        q.restore_kept_on_owner(rq::kept(&q, None).await);
        q.restart_on_owner(Default::default(), d.now());
        (d.q, d.events) = (q, events);
        if editor {
            d.hold(b, &v);
        }
        d.link().await;
        assert_eq!(d.masters(b), masters, "the master the old hub left");
        let k = d.kept_as(b, &id, "running").await;
        assert_eq!(
            k.nonce,
            d.runner_nonce(b, &id, 1),
            "reattached by its nonce"
        );
        d.sessions(b);
        let held = d.hub_log(b, &id);
        d.release(b, &id);
        let theirs = d.runner_log(b, &id, 1).await;
        if !editor {
            // the job's log and result wait for its keys, and the user is asked for them
            let told = d.told.clone();
            d.drive("the hub asks for the keys", |_, _, _| {
                saman::lock(&told)
                    .iter()
                    .any(|(e, data)| e == "runners/need-keys" && data == &json!({"names": [KEY]}))
                    .then_some(())
            })
            .await;
            assert!(d.outcomes.is_empty(), "{:?}", d.outcomes);
            assert_eq!(d.hub_log(b, &id), held, "the log waits for the keys");
            d.hold(b, &v);
        }
        let (attempt, result) = d.done(&id).await;
        d.the_jobs_own_verdict(b, &id, attempt, &result, &theirs);
        assert_eq!(sent(&d.q, &id), 0, "no key was sent again");
        assert!(d.lost.is_empty(), "{:?}", d.lost);
        d.no_key_bytes(b, &v);
        d.end(b).await;
    }

    /// [C] A dev-hub restart while a keyed job runs, the editor connected: it gives the keys back at once.
    #[test]
    #[ignore = "fleet"]
    fn dev_hub_restart() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                restart(b, "restart", true).await;
            })
        })
        .unwrap()
    }

    /// [C] A dev-hub restart while a keyed job runs, with no editor: "needs your keys", and the job's log and verdict
    /// wait for them.
    #[test]
    #[ignore = "fleet"]
    fn dev_hub_restart_without_the_editor() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                restart(b, "restartne", false).await;
            })
        })
        .unwrap()
    }

    /// [C] Four jobs at once on one runner (`fleet.sh up --max-sessions 3`, the cap Tailscale SSH sets): they all run
    /// over the one link's three sessions, a round trip rides the control channel with all three taken, and every
    /// job ends with its own verdict.
    #[test]
    #[ignore = "fleet"]
    fn max_sessions_3() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "maxs", "r1", "dedicated");
                d.link().await;
                let ids = ["xmax1", "xmax2", "xmax3", "xmax4"];
                for id in ids {
                    d.submit(d.job(id, PARK, &[]));
                }
                for id in ids {
                    d.parked(b, id).await;
                }
                assert_eq!(d.q.runner_jobs_on_owner("r1"), 4);
                assert_eq!(d.sessions(b), 3, "the link's three sessions");
                d.t.round_trip("r1")
                    .await
                    .expect("a round trip with the three sessions taken");
                let mut theirs = vec![];
                for id in ids {
                    d.release(b, id);
                    theirs.push(d.runner_log(b, id, 1).await);
                }
                for (id, log) in ids.iter().zip(theirs) {
                    let (attempt, result) = d.done(id).await;
                    d.the_jobs_own_verdict(b, id, attempt, &result, &log);
                }
                assert!(d.lost.is_empty(), "{:?}", d.lost);
                d.end(b).await;
            })
        })
        .unwrap()
    }

    /// [C] The runner's disk falls below its floor during a job (its folder's figures, as a test build reads them):
    /// the job's helper stops it with `infra: disk`, the guard's verdict, never `red`; the link stays up.
    #[test]
    #[ignore = "fleet"]
    fn disk_full_during_a_job() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "disk", "r1", "dedicated");
                d.link().await;
                d.submit(d.job(
                    "xdisk",
                    "echo parked; while :; do echo grows; sleep 1; done",
                    &[],
                ));
                d.parked(b, "xdisk").await;
                let full = QUIET_MACHINE.replace("\"disk_free_gb\": 100", "\"disk_free_gb\": 5");
                sh(
                    b,
                    "r1",
                    &format!("printf %s '{full}' > {}/test-machine.json", d.root),
                );
                let (attempt, result) = d.done("xdisk").await;
                assert_eq!(
                    (attempt, &result["verdict"]),
                    (1, &json!({"Infra": forseti::classify::infra::DISK})),
                    "{result}"
                );
                assert!(d.lost.is_empty(), "{:?}", d.lost);
                d.sessions(b);
                assert!(d.sessions_max <= 3);
                d.end(b).await;
            })
        })
        .unwrap()
    }

    /// [C] §4.8 on a real runner: two idle build dirs past their age in the runner's register, reported at hello. On
    /// the user's `reclaim` the hub orders the one not pinned removed; the runner re-checks it, removes it and answers,
    /// and it leaves the hub's register. The one the user pinned stays, and so does a folder the register doesn't hold.
    #[test]
    #[ignore = "fleet"]
    fn fleet_guard_evicts_an_idle_build_dir_on_order() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| saman::Executor::new(2).unwrap().block_on(async move {
            let mut d = Drill::new(b, "guard", "r1", "dedicated");
            let item = |sid: &str| {
                format!(
                    r#"{{"item": {{"id": "build:{sid}", "kind": "build-dir", "owner": "p", "machine": "", "bytes": 1000000, "last_used": 1, "created": 1, "name": null, "budget_bytes": null, "trust": "Private"}}, "rel": "slots-target/{sid}", "measured": 0}}"#
                )
            };
            let reg = format!(
                r#"{{"version": 1, "round": 0, "items": [{}, {}]}}"#,
                item("sx"),
                item("sy")
            );
            sh(
                b,
                "r1",
                &format!(
                    "mkdir -p {r}/slots-target/sx {r}/slots-target/sy {r}/stray && echo x > {r}/slots-target/sx/f \
                     && echo y > {r}/slots-target/sy/f && printf %s '{reg}' > {r}/register.json",
                    r = d.root
                ),
            );
            d.link().await;
            d.drive("r1's disk report", |q, _, _| {
                q.disk_view_on_owner(Some("r1"), 0)
                    .first()
                    .filter(|v| v.items.len() >= 2)
                    .map(|_| ())
            })
            .await;
            d.q.disk_pin_on_owner("r1", "build:sy", true).unwrap();
            let rx = d.q.disk_reclaim_on_owner("r1", false).unwrap();
            let plan = stund::timeout(std::time::Duration::from_secs(30), rx)
                .await
                .expect("the runner answered the reclaim")
                .expect("the link stayed up");
            assert_eq!(
                plan.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
                vec!["build:sx"]
            );
            d.drive("build:sx evicted", |q, _, _| {
                let v = q.disk_view_on_owner(Some("r1"), 0);
                (!v[0].items.iter().any(|(i, _)| i.id == "build:sx")).then_some(())
            })
            .await;
            let left = sh(
                b,
                "r1",
                &format!(
                    "ls {r}/slots-target; test -d {r}/stray && echo stray",
                    r = d.root
                ),
            );
            assert_eq!(
                left.split_whitespace().collect::<Vec<_>>(),
                vec!["sy", "stray"]
            );
            assert!(d.lost.is_empty(), "{:?}", d.lost);
            d.end(b).await;
        }))
        .unwrap()
    }

    /// What the ladder row's job does when the machine's memory falls short for another program's sake (the user's
    /// ruling, 2026-12-14: on a desktop the user uses, our jobs give way): its attempt 1 is frozen and marked
    /// (`frozen-for-load`), never killed, as it uses less than it reserved. When the memory is calm again it is let go on,
    /// and it ends with its own verdict; the verdict is returned.
    async fn frozen_then_let_go(d: &mut Drill, b: &saman::Blocking, id: &str) -> Value {
        let mark = format!("{}/jobs/{id}.1/frozen-for-load", d.root);
        let runner = d.runner.clone();
        let test = format!("test -e {mark}");
        skuld::wait_until_async(&format!("{id} frozen for the load"), WAIT, || {
            std::future::ready(ssh(b, &runner, &test).status.success().then_some(()))
        })
        .await;
        sh(
            b,
            &runner,
            &format!("printf %s '{QUIET_MACHINE}' > {}/test-machine.json", d.root),
        );
        let gone = format!("! {test}");
        skuld::wait_until_async(&format!("{id} let go on"), WAIT, || {
            std::future::ready(ssh(b, &runner, &gone).status.success().then_some(()))
        })
        .await;
        d.release(b, id);
        let (attempt, result) = d.done(id).await;
        assert_eq!(attempt, 1, "{result}");
        assert_ne!(
            result["verdict"],
            json!({"Infra": forseti::classify::infra::KILLED}),
            "{result}"
        );
        result["verdict"].clone()
    }

    /// [C] The runner's memory falls into danger during a job on a `workstation` runner (its folder's figures) and the
    /// job uses less than it reserved: its ladder freezes it for the load (`frozen-for-load`), never kills it; once the
    /// memory is calm it goes on and ends with its own verdict; the link stays up.
    #[test]
    #[ignore = "fleet"]
    fn ladder_freezes_a_job_within_its_reserve() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "ladder", "r1", "workstation");
                d.link().await;
                d.submit(d.job(
                    "xladder",
                    "echo parked; mkfifo /tmp/gate; read x < /tmp/gate",
                    &[],
                ));
                d.parked(b, "xladder").await;
                let danger = QUIET_MACHINE
                    .replace("\"mem_available_mib\": 8192", "\"mem_available_mib\": 512");
                sh(
                    b,
                    "r1",
                    &format!("printf %s '{danger}' > {}/test-machine.json", d.root),
                );
                frozen_then_let_go(&mut d, b, "xladder").await;
                assert!(d.lost.is_empty(), "{:?}", d.lost);
                d.sessions(b);
                assert!(d.sessions_max <= 3);
                d.end(b).await;
            })
        })
        .unwrap()
    }

    /// The other hub's job and its reservation on r1 go at the end of the row, failed or not: a live one would stand
    /// in the next rows' ladders. The row ends it ([`OtherHubGoes::end`]) after its runtime ended. A row that fails
    /// drops it unended: the drop cleans up on that panic path only (it runs on the row's entry thread, outside the
    /// runtime, as the panic leaves it); an unended guard on the normal path is a bug of the row, and fails it.
    struct OtherHubGoes {
        ended: bool,
    }

    impl OtherHubGoes {
        fn clean(b: &saman::Blocking) {
            ssh(
                b,
                "r1",
                "systemctl --user stop dr-other-hub; \
                 rm -f $XDG_RUNTIME_DIR/forseti/reservations/drgnx-hub-other.xother-1.json",
            );
        }

        /// The row's end: the other hub's job and its reservation gone.
        fn end(mut self, b: &saman::Blocking) {
            Self::clean(b);
            self.ended = true;
        }
    }

    impl Drop for OtherHubGoes {
        fn drop(&mut self) {
            if self.ended {
                return;
            }
            if saman::unwinding(Self::clean).is_none() {
                panic!("OtherHubGoes dropped without its end");
            }
        }
    }

    /// [C] As the ladder row, beside another hub's young job on the same runner whose reservation is a little smaller
    /// than ours (and more than our job uses yet): our hub holds the most memory by the counting rule, so its ladder
    /// is the one that acts, and freezes our job, which uses less than it reserved (never kills it). The other job is a live `sleep` of the
    /// runner's user with a reservation file, as another hub's `serve` writes one.
    #[test]
    #[ignore = "fleet"]
    fn ladder_beside_another_hub_acts_by_the_counting_rule() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
        let gone = OtherHubGoes { ended: false };
            saman::Executor::new(2).unwrap().block_on(async move {
        let mut d = Drill::new(b, "ladder2", "r1", "workstation");
        d.link().await;
        d.submit(d.job(
            "xladder2",
            "echo parked; mkfifo /tmp/gate; read x < /tmp/gate",
            &[],
        ));
        d.parked(b, "xladder2").await;
        let dir = "$XDG_RUNTIME_DIR/forseti/reservations";
        let ours: Value = serde_json::from_str(&sh(
            b,
            "r1",
            &format!("cat {dir}/drgnx-hub-ladder2.xladder2-1.json"),
        ))
        .unwrap();
        let reserve = ours["reserve_mib"].as_u64().unwrap() - 1;
        let other = sh(
            b,
            "r1",
            "systemd-run --user --quiet --collect --unit=dr-other-hub sleep 600 && \
             systemctl --user show -p MainPID --value dr-other-hub",
        );
        let start = sh(b, "r1",&format!("cut -d' ' -f22 /proc/{other}/stat"));
        let boot = sh(b, "r1","cat /proc/sys/kernel/random/boot_id");
        let r = json!({"scheduler": "drgnx-hub-other", "pid": other.parse::<u32>().unwrap(), "boot_id": boot,
                       "start_time": start.parse::<u64>().unwrap(), "job": "xother-1", "reserve_mib": reserve,
                       "current_mib": 0, "expires": now() + 3600});
        sh(
            b,
            "r1",
            &format!("printf %s '{r}' > {dir}/drgnx-hub-other.xother-1.json"),
        );
        let danger =
            QUIET_MACHINE.replace("\"mem_available_mib\": 8192", "\"mem_available_mib\": 512");
        sh(
            b,
            "r1",
            &format!("printf %s '{danger}' > {}/test-machine.json", d.root),
        );
        frozen_then_let_go(&mut d, b, "xladder2").await;
        d.end(b).await;
        });
        gone.end(b);
        })
        .unwrap()
    }

    /// [C] The runner's host key changes while a job runs there: its connection ends (the hub hears the channel end),
    /// and every new dial is refused as a changed host key, never accepted: the runner shows `needs a login` with the
    /// command to run, and the attempt stays detached. Once the user has checked and accepted the key at a terminal,
    /// the hub dials again and the job reattaches.
    #[test]
    #[ignore = "fleet"]
    fn host_key_change_needs_login() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "hostkey", "r1", "dedicated");
                d.link().await;
                d.submit(d.job("xhost", PARK, &[]));
                d.parked(b, "xhost").await;
                d.sessions(b);
                let known = d.dir.path().join("known_hosts");
                let good = eitri::fs::read_to_string_async(&known).await.unwrap();
                let other = d.dir.path().join("other");
                let made = ratatoskr::proc::Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", ""])
                    .arg("-f")
                    .arg(&other)
                    .status_async()
                    .await
                    .unwrap();
                assert!(made.success());
                let key = eitri::fs::read_to_string_async(other.with_extension("pub"))
                    .await
                    .unwrap();
                let key: Vec<&str> = key.split_whitespace().take(2).collect();
                let changed: String = good
                    .lines()
                    .map(|l| match l.split_whitespace().next() {
                        Some(h) if h.split(',').any(|h| h == "r1") => {
                            format!("r1 {}\n", key.join(" "))
                        }
                        _ => format!("{l}\n"),
                    })
                    .collect();
                // the runner's connection ends under the link
                let (_, sshd) = d.the_serve(b);
                sh(b, "r1", &format!("kill -KILL {sshd}"));
                let why = d
                    .drive("the link lost", |_, _, lost| lost.first().cloned())
                    .await;
                assert!(why.contains("without bye"), "{why}");
                d.serve_gone(b).await;
                if let Some(s) = d.q.session_on_owner("r1") {
                    s.close().await;
                }
                // the runner comes back with another host key (here: the hub's known key no longer matches it; this row's own
                // ssh, which shares the known hosts, waits until the key is accepted again)
                eitri::fs::write_async(&known, &changed).await.unwrap();
                // the hub's dial, as the registry's: refused, and the runner waits for the user
                match d.q.dial(&*d.t, &d.cfg(), d.remote()).await {
                    Err(LinkError::HostKeyChanged(_)) => {}
                    Err(e) => panic!("{e}"),
                    Ok(()) => panic!("a changed host key was accepted"),
                }
                assert_eq!(
                    eitri::fs::read_to_string_async(&known).await.unwrap(),
                    changed,
                    "never accepted"
                );
                d.pump();
                assert_eq!(
                    d.q.runner_on_owner("r1").unwrap().state.text(),
                    "needs a login: ssh r1 true"
                );
                let k = d.kept(b, "xhost").await;
                assert_eq!((k.len(), k[0].state.as_str()), (1, "detached"), "{k:?}");
                // the user logs in and accepts the runner's key
                eitri::fs::write_async(&known, &good).await.unwrap();
                d.relink().await;
                let k = d.kept_as(b, "xhost", "running").await;
                assert_eq!(
                    k.nonce,
                    d.runner_nonce(b, "xhost", 1),
                    "reattached by its nonce"
                );
                d.release(b, "xhost");
                let theirs = d.runner_log(b, "xhost", 1).await;
                let (attempt, result) = d.done("xhost").await;
                d.the_jobs_own_verdict(b, "xhost", attempt, &result, &theirs);
                assert_eq!(d.lost.len(), 1, "{:?}", d.lost);
                d.end(b).await;
            })
        })
        .unwrap()
    }

    /// The runners' linger turned on or off (WORD `enable` or `disable`) through the fleet's share, as the image's
    /// `fleet-linger` and `fleet-nolinger` units read it (the rows run as `runner` and can't be root there); returns once
    /// runner 1 says so, with the file gone again.
    async fn set_linger(b: &saman::Blocking, word: &str) {
        let share = PathBuf::from(stig::var("DRGNX_FLEET_SHARE").unwrap());
        for w in ["enable", "disable"] {
            annall::done(
                eitri::fs::remove_file_async(share.join(format!("{w}-linger"))).await,
                "std::fs::remove_file",
            );
        }
        let file = share.join(format!("{word}-linger"));
        eitri::fs::write_async(&file, b"").await.unwrap();
        let want = if word == "enable" { "yes" } else { "no" };
        skuld::wait_until_async(&format!("linger {want} on r1"), WAIT, || {
            let said = sh(
                b,
                "r1",
                "loginctl show-user $(id -u) --property=Linger --value",
            );
            std::future::ready((said == want).then_some(()))
        })
        .await;
        eitri::fs::remove_file_async(&file).await.unwrap();
    }

    /// Puts linger back on when a row that turned it off fails before it did so itself. On the normal path the row
    /// turns linger on again itself and ends the guard ([`LingerBack::end`], no work); a row that fails drops it
    /// unended, and the drop puts linger back on that panic path only (on the row's entry thread, outside the
    /// runtime). An unended guard on the normal path is a bug of the row, and fails it.
    struct LingerBack {
        ended: bool,
    }

    impl LingerBack {
        fn end(mut self) {
            self.ended = true;
        }

        fn put_back(b: &saman::Blocking) {
            let share = PathBuf::from(stig::var("DRGNX_FLEET_SHARE").unwrap());
            annall::done(
                eitri::fs::remove_file(b, share.join("disable-linger")),
                "std::fs::remove_file",
            );
            annall::done(
                eitri::fs::write(b, share.join("enable-linger"), b""),
                "eitri::fs::write",
            );
        }
    }

    impl Drop for LingerBack {
        fn drop(&mut self) {
            if self.ended {
                return;
            }
            if saman::unwinding(Self::put_back).is_none() {
                panic!("LingerBack dropped without its end");
            }
        }
    }

    /// [C] Linger turned off between two `hello`s while a job runs: the second `hello` says so, and from then on the
    /// job's attempt has no grace (its job ends with the login), so the link lost afterwards puts it back in the queue
    /// at once, with no time passed on the queue's clock and no verdict. Linger is put back at the end, and the job's
    /// container, if it outlived the login, goes.
    #[test]
    #[ignore = "fleet"]
    fn linger_removed_between_two_hellos() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            let back = LingerBack { ended: false };
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "nolinger", "r1", "dedicated");
                d.link().await;
                d.submit(d.job("xnolinger", PARK, &[]));
                d.parked(b, "xnolinger").await;
                let k = d.kept(b, "xnolinger").await;
                assert_eq!((k.len(), k[0].state.as_str()), (1, "running"), "{k:?}");
                // linger goes; the hub's next link (on the same master: the login stays) says so at its hello
                set_linger(b, "disable").await;
                d.unlink(b).await;
                d.relink().await;
                // the login ends: the link is lost, and the attempt goes back to the queue at once
                let (_, sshd) = d.the_serve(b);
                sh(b, "r1", &format!("kill -KILL {sshd}"));
                let why = d
                    .drive("the link lost", |_, _, lost| lost.first().cloned())
                    .await;
                assert!(why.contains("without bye"), "{why}");
                let k = d.kept_as(b, "xnolinger", "requeued").await;
                assert_eq!(k.attempt, 1);
                assert_eq!(d.jump, 0, "no time passed on the queue's clock");
                assert!(d.outcomes.is_empty(), "no verdict: {:?}", d.outcomes);
                set_linger(b, "enable").await;
                sh(
                    b,
                    "r1",
                    &format!(
                        "podman rm -f -t 0 {}-xnolinger >/dev/null 2>&1; true",
                        d.prefix
                    ),
                );
                d.end(b).await;
            });
            back.end();
        })
        .unwrap()
    }

    /// The wall time of SET jobs (each a few seconds of the shell's own work) over RUNNERS, from the first submit to
    /// the last verdict, read on CLOCK. Each job asks for all of a runner's cores, so a runner runs one at a time:
    /// the fake runners share their host's cores, and a job of one core would let one runner run the whole set at
    /// once, leaving a second runner nothing to add.
    async fn set_wall(
        b: &saman::Blocking,
        name: &str,
        runners: &[&str],
        set: usize,
        clock: &dyn Fn() -> stund::real::Instant,
    ) -> std::time::Duration {
        let mut d = Drill::new(b, name, runners[0], "dedicated");
        d.a_set = true;
        d.link().await;
        let mut more = vec![];
        for r in &runners[1..] {
            let root = root(b, r, &format!("dr-{name}"));
            let mut c = d.cfg();
            c.name = r.to_string();
            c.host = r.to_string();
            for w in c.remote.control.iter_mut() {
                *w = w.replace(&d.root, &root);
            }
            let channels = d.t.open(&c).await.expect("the second runner opens");
            let s = Session::start(r, channels, d.q.route(), d.q.link_events());
            d.q.add_runner_on_owner(
                RemoteRunner {
                    os: Default::default(),
                    name: r.to_string(),
                    trust: RunnerTrust::Mine,
                    arch: std::env::consts::ARCH.into(),
                    accept: forseti::Accept::All,
                    grace_s: 600,
                    image: Some(d.img.clone()),
                    role: d.role(),
                },
                s,
            );
            more.push((r.to_string(), root));
        }
        let names: Vec<String> = runners.iter().map(|r| r.to_string()).collect();
        d.drive("every runner ready", |q, _, _| {
            names
                .iter()
                .all(|n| q.runner_on_owner(n).is_some_and(|r| r.state.is_ready()))
                .then_some(())
        })
        .await;
        let work = "i=0; while [ $i -lt 300000 ]; do i=$((i+1)); done; echo done";
        let cores: u32 = sh(b, runners[0], "nproc").parse().unwrap();
        let start = clock();
        for i in 0..set {
            // each job its own command, so none has history: a small job with history skips the gap, and the set
            // would no longer be bound by it
            let mut job = d.job(&format!("xset{i}"), &format!("{work} {i}"), &[]);
            job.spec.cores = Range {
                min: cores,
                max: cores,
            };
            d.submit(job);
        }
        d.drive("every verdict", |_, o, _| {
            (o.iter()
                .filter(
                    |o| matches!(o, Outcome::Done { result, .. } if result["verdict"] == "Pass"),
                )
                .count()
                == set)
                .then_some(())
        })
        .await;
        let wall = clock() - start;
        for (r, _) in &more {
            if let Some(s) = d.q.session_on_owner(r) {
                s.close().await;
            }
            d.t.stop(r).await;
        }
        d.end(b).await;
        wall
    }

    /// A set of jobs spreads over a fleet of two within 0.6 × the same set's wall on one runner of that fleet, in
    /// the same run (so the bound needs no wall-clock constant). A runner runs one job at a time and the jobs are
    /// short, so the set is bound by the gap between two starts on a machine ([`forseti::admit::START_GAP_S`]): one
    /// runner needs (SET − 1) gaps, two about half as many. SET keeps one runner's gaps within half of the row's wait.
    #[test]
    #[ignore = "timing: fleet throughput"]
    fn a_set_spreads_over_two_runners_within_its_bound() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                const SET: usize = (WAIT / 2 / forseti::admit::START_GAP_S) as usize + 1;
                let clock = stund::real::instant;
                let one = set_wall(b, "set1", &["r1"], SET, &clock).await;
                let two = set_wall(b, "set2", &["r1", "r2"], SET, &clock).await;
                annall::out_line(&format!(
                    "the set of {SET}: one runner {one:?}, two {two:?}"
                ));
                assert!(
                    two.as_secs_f64() <= 0.6 * one.as_secs_f64(),
                    "two runners took {two:?}, one took {one:?}"
                );
            })
        })
        .unwrap()
    }

    /// [C] (design §5.2 item 2, the repin deadlock of 2026-11-17): a runner with room for two, an image job and four
    /// jobs that need it, the four submitted first. Without `needs` the four took both places and waited on an image
    /// that never got one; with it, the image job starts first, every consumer starts after it passed, and all pass.
    #[test]
    #[ignore = "fleet"]
    fn the_repin_deadlock_cannot_happen() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "needs", "r1", "dedicated");
                d.link().await;
                let cores: u32 = sh(b, "r1", "nproc").parse().unwrap();
                let half = Range {
                    min: (cores / 2).max(1),
                    max: (cores / 2).max(1),
                };
                for i in 0..4 {
                    let mut consumer = d.job(&format!("use{i}"), "echo used", &[]);
                    consumer.spec.cores = half;
                    consumer.spec.needs = vec![forseti::JobId("img".into())];
                    d.submit(consumer);
                }
                let mut img = d.job("img", "sleep 20; echo built", &[]);
                img.spec.cores = half;
                d.submit(img);
                let ended: Vec<String> = d
                    .drive("every verdict", |_, o, _| {
                        let ended: Vec<String> = o
                            .iter()
                            .filter_map(|o| match o {
                                Outcome::Done { id, result, .. } => {
                                    assert_eq!(result["verdict"], "Pass", "{id}: {result}");
                                    Some(id.clone())
                                }
                                _ => None,
                            })
                            .collect();
                        (ended.len() == 5).then_some(ended)
                    })
                    .await;
                assert_eq!(
                    ended[0], "img",
                    "a consumer ended before the job it needs: {ended:?}"
                );
                d.end(b).await;
            })
        })
        .unwrap()
    }
}

/// A networked runner job (`fleet.sh test net::`): its relay sidecar under the job's helper, the helper's proxy on
/// the far end of the relay, and what is left when it ends.
mod net {
    use super::*;

    /// Job ID on R1 with a grant listing [`LISTED`], whose script SCRIPT parks: what the runner holds while it
    /// runs (its podman containers' names), then its log after release, once it ended with its own verdict.
    async fn run_parked(
        b: &saman::Blocking,
        d: &mut Drill,
        id: &str,
        script: &str,
    ) -> (Vec<String>, String) {
        let mut job = d.job(id, &format!("{script}; {PARK}"), &[]);
        job.place.net_hosts = vec![LISTED.into()];
        d.submit(job);
        d.parked(b, id).await;
        let during = names(b, &d.runner);
        d.release(b, id);
        let theirs = d.runner_log(b, id, 1).await;
        let (attempt, result) = d.done(id).await;
        d.the_jobs_own_verdict(b, id, attempt, &result, &theirs);
        (during, String::from_utf8_lossy(&theirs).into_owned())
    }

    /// RUNNER's podman containers, by name.
    fn names(b: &saman::Blocking, runner: &str) -> Vec<String> {
        sh(b, runner, "podman ps -a --format '{{.Names}}'")
            .lines()
            .map(String::from)
            .collect()
    }

    /// The `net HOST:PORT CODE` answers LOG holds for TARGET.
    fn answers(log: &str, target: &str) -> Vec<String> {
        let line = format!("net {target} ");
        log.lines()
            .filter_map(|l| l.strip_prefix(line.as_str()).map(String::from))
            .collect()
    }

    /// [C] A networked runner job reaches the hosts its grant lists through its proxy and nothing else: an unlisted
    /// host is refused (403), a listed one passes the allow-list, the container has the loopback only, and an address
    /// dialled directly is unreachable.
    #[test]
    #[ignore = "fleet"]
    fn a_networked_runner_job_reaches_only_its_list() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| saman::Executor::new(2).unwrap().block_on(async move {
        let mut d = Drill::new(b, "netl", "r1", "dedicated");
        d.link().await;
        let script = format!(
            "{NET_PROBE}probe {UNLISTED}; probe {LISTED}; echo \"ifaces $(sed -n '3,$s/:.*//p' /proc/net/dev | tr -d ' ' | tr '\\n' ' ')\"; \
             if (exec 3<>/dev/tcp/1.1.1.1/80) 2>/dev/null; then echo direct open; else echo direct refused; fi"
        );
        let (_, log) = run_parked(b, &mut d,"xnetl", &script).await;
        assert_eq!(answers(&log, UNLISTED), ["403"], "{log}");
        let listed = answers(&log, LISTED);
        assert!(
            listed.len() == 1 && !listed[0].is_empty() && listed[0] != "403",
            "a listed host passes the allow-list: {listed:?}"
        );
        assert!(log.lines().any(|l| l.trim_end() == "ifaces lo"), "{log}");
        assert!(log.lines().any(|l| l == "direct refused"), "{log}");
        d.end(b).await;
        }))
        .unwrap()
    }

    /// [C] While a networked runner job runs, its sidecar runs beside it; once it ended, neither the job's
    /// container nor its sidecar is left on the runner.
    #[test]
    #[ignore = "fleet"]
    fn the_runner_job_leaves_no_sidecar() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "nets", "r1", "dedicated");
                d.link().await;
                let (during, _) = run_parked(b, &mut d, "xnets", "true").await;
                let job = format!("{}-xnets", d.prefix);
                assert!(during.contains(&job), "{during:?}");
                assert!(
                    during
                        .iter()
                        .any(|n| n.contains("-px-") && n.ends_with("xnets")),
                    "the sidecar ran beside the job: {during:?}"
                );
                let mine = |n: &String| n.ends_with("xnets");
                skuld::wait_until("the job's containers are gone", 60, || {
                    (!names(b, &d.runner).iter().any(mine)).then_some(())
                });
                d.end(b).await;
            })
        })
        .unwrap()
    }

    /// [C] A runner job never reaches the reserved host: its proxy refuses `host.drgnx.internal` (a runner has no
    /// host grants), whatever the port.
    #[test]
    #[ignore = "fleet"]
    fn reserved_host_is_refused_on_a_runner() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "netr", "r1", "dedicated");
                d.link().await;
                let script = format!(
                    "{NET_PROBE}probe host.drgnx.internal:22; probe host.drgnx.internal:8080"
                );
                let (_, log) = run_parked(b, &mut d, "xnetr", &script).await;
                for p in ["22", "8080"] {
                    assert_eq!(
                        answers(&log, &format!("host.drgnx.internal:{p}")),
                        ["403"],
                        "{log}"
                    );
                }
                d.end(b).await;
            })
        })
        .unwrap()
    }
}

/// The artifact, cache, ptrace and allow-list rows of the runners plan's Tasks 12-17 (Wave C1), on a real runner.
mod artifact_rows {
    use super::*;
    use forseti::{ArtifactBuild, ArtifactKey, ArtifactUse, CacheSpec, ImageBuild, Role, Sharing};
    use ratatoskr::runners::sync::{self, Frozen, Visibility};
    use sleipnir::linux::podman::Feature;
    use std::collections::BTreeSet;

    fn key(c: char) -> ArtifactKey {
        ArtifactKey(c.to_string().repeat(64))
    }

    fn command_build(d: &Drill, key: &ArtifactKey, name: &str, step: &str) -> JobSpec {
        let mut s = d.job("xbuild", "true", &[]).spec;
        s.derived.expand = true;
        s.derived.build = Some(ArtifactBuild {
            kind: "command".into(),
            key: key.clone(),
            name: name.into(),
            steps: vec![vec!["sh".into(), "-c".into(), step.into()]],
            keep: None,
            image: None,
        });
        s
    }

    fn uses(name: &str, kind: &str, use_: &str, key: &ArtifactKey, build: JobSpec) -> ArtifactUse {
        ArtifactUse {
            name: name.into(),
            kind: kind.into(),
            use_: use_.into(),
            at: None,
            key: key.clone(),
            route: None,
            build: Some(Box::new(build)),
        }
    }

    /// Submits S and waits for its result: its verdict and the hub's copy of its log.
    async fn run(b: &saman::Blocking, d: &mut Drill, s: Submit) -> (Value, String) {
        let id = s.id.clone();
        d.submit(s);
        let (_, result) = d.done(&id).await;
        let log = String::from_utf8_lossy(&d.hub_log(b, &id)).into_owned();
        (result, log)
    }

    fn passed(result: &Value, log: &str) {
        assert_eq!(result["verdict"], "Pass", "{result}\n{log}");
    }

    /// A git tree of FILES the runner can be sent (its origin a bare folder beside it), frozen as a job's inputs.
    fn tree(b: &saman::Blocking, dir: &Path, files: &[(&str, &str)]) -> (Frozen, JobTrust) {
        let git = |args: &[&str]| {
            let out = ratatoskr::proc::Command::new("git")
                .args(["-C", dir.join("work").to_str().unwrap()])
                .args(args)
                .output(b)
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {:?}", out.stderr);
        };
        let origin = dir.join("origin.git");
        if !eitri::fs::present(b, &origin) {
            eitri::fs::create_dir_all(b, dir.join("work")).unwrap();
            let o = ratatoskr::proc::Command::new("git")
                .args(["init", "-q", "--bare", origin.to_str().unwrap()])
                .output(b)
                .expect("git");
            assert!(o.status.success());
            git(&["init", "-q"]);
            git(&["config", "user.email", "t@t"]);
            git(&["config", "user.name", "t"]);
            git(&["remote", "add", "origin", origin.to_str().unwrap()]);
        }
        for (f, text) in files {
            eitri::fs::write(b, dir.join("work").join(f), text).unwrap();
        }
        git(&["add", "-A"]);
        git(&["commit", "-qm", "c"]);
        git(&["push", "-q", origin.to_str().unwrap(), "HEAD:main"]);
        git(&[
            "fetch",
            "-q",
            origin.to_str().unwrap(),
            "+refs/heads/*:refs/remotes/origin/*",
        ]);
        let frozen = sync::freeze(
            b,
            &dir.join("work"),
            &[],
            Visibility::Private,
            false,
            &dir.join("blobs"),
        )
        .expect("the inputs freeze");
        let trust = frozen.trust(&[]);
        (frozen, trust)
    }

    /// Job ID in the tree FROZEN, running SCRIPT.
    fn on_tree(d: &Drill, id: &str, script: &str, (frozen, trust): (Frozen, JobTrust)) -> Submit {
        let mut s = d.job(id, script, &[]);
        s.spec.tree = frozen.worktree.clone();
        s.spec.trust = trust;
        s.inputs = Some(frozen);
        s
    }

    fn image_build(key: &ArtifactKey, digest: Option<&str>) -> ArtifactBuild {
        ArtifactBuild {
            kind: "image".into(),
            key: key.clone(),
            name: "ci".into(),
            steps: vec![],
            keep: None,
            image: Some(ImageBuild {
                containerfile: "Containerfile".into(),
                context: ".".into(),
                repo: "registry.invalid/ci".into(),
                digest: digest.map(String::from),
                index: None,
                allow: vec![],
            }),
        }
    }

    /// [C] A `command` artifact is made by one job, committed, and mounted read-only at its placeholder in the next:
    /// the consumer reads what was made and a write into it fails.
    #[test]
    #[ignore = "fleet"]
    fn a_command_artifact_mounts_read_only_at_its_placeholder() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| saman::Executor::new(2).unwrap().block_on(async move {
            let mut d = Drill::new(b, "artc", "r1", "dedicated");
            d.link().await;
            let k = key('c');
            let build = command_build(&d, &k, "gen", "echo hello > {out}/f");
            let mut s = d.job(
                "xart1",
                "cat {art:gen}/f; if sh -c 'echo x > {art:gen}/g' 2>/dev/null; then echo wrote; else echo readonly; fi",
                &[],
            );
            s.spec.derived.expand = true;
            s.spec.artifacts = vec![uses("gen", "command", "ro", &k, build)].into();
            let (result, log) = run(b, &mut d, s).await;
            passed(&result, &log);
            assert!(log.lines().any(|l| l == "hello"), "{log}");
            assert!(log.lines().any(|l| l == "readonly"), "{log}");
            assert!(!log.contains("wrote"), "{log}");
            d.end(b).await;
        }))
        .unwrap()
    }

    /// A job of ROLE using the cache `cc` (shared), running SCRIPT.
    fn cache_job(d: &Drill, id: &str, role: Role, script: &str) -> Submit {
        let mut s = d.job(id, script, &[]);
        s.spec.role = role;
        s.spec.derived.expand = true;
        s.spec.derived.caches = vec![CacheSpec {
            name: "cc".into(),
            inside: "/cc".into(),
            kind: None,
            sharing: Sharing::Shared,
            budget_gib: None,
            env: vec![],
            readonly_env: vec![],
            size_env: None,
            stats: None,
        }];
        s
    }

    /// [C] What an author plants in its cache never reaches a gate: the gate's partition is its own, the author sees
    /// the gate's read-only (a write fails), and the gate's next run lists only what gates made.
    #[test]
    #[ignore = "fleet"]
    fn an_authors_planted_ccache_entry_never_reaches_a_gate() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| saman::Executor::new(2).unwrap().block_on(async move {
            let mut d = Drill::new(b, "artk", "r1", "dedicated");
            d.link().await;
            let g1 = cache_job(&d, "xg1", Role::Gate, "echo gate > {cache:cc}/g");
            let (r, log) = run(b, &mut d, g1).await;
            passed(&r, &log);
            let a1 = cache_job(
                &d,
                "xa1",
                Role::Author,
                "echo planted > {cache:cc}/planted; echo seen $(ls {gate:cc}); \
                 if sh -c 'echo x > {gate:cc}/z' 2>/dev/null; then echo wrote-gate; else echo gate-readonly; fi",
            );
            let (r, log) = run(b, &mut d, a1).await;
            passed(&r, &log);
            assert!(log.lines().any(|l| l == "seen g"), "{log}");
            assert!(log.lines().any(|l| l == "gate-readonly"), "{log}");
            let g2 = cache_job(&d, "xg2", Role::Gate, "echo has $(ls {cache:cc})");
            let (r, log) = run(b, &mut d, g2).await;
            passed(&r, &log);
            assert!(log.lines().any(|l| l == "has g"), "{log}");
            d.end(b).await;
        }))
        .unwrap()
    }

    /// [C] An `image` artifact is built from the tree once for two consumers, who run in it by its id: the one image
    /// on the runner carries the artifact's key as its label.
    #[test]
    #[ignore = "fleet"]
    fn an_image_artifact_is_built_once_and_used_by_id() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
        // frozen outside the runtime: the freeze runs its own
        let base = "registry.fedoraproject.org/fedora:45";
        let dir = tempfile::tempdir().unwrap();
        let containerfile = format!("FROM {base}\nRUN echo built-here > /marker\n");
        let frozen = tree(b, dir.path(),&[("Containerfile", &containerfile)]);
        saman::block_on_current(async move {
            let mut d = Drill::new(b, "arti", "r1", "dedicated");
            d.sends_trees = true;
            d.link().await;
            let k = key('1');
            let art = |d: &Drill| {
                let mut spec = d.job("xbuild", "true", &[]).spec;
                spec.derived.build = Some(image_build(&k, None));
                spec.tree = frozen.0.worktree.clone();
                uses("ci", "image", "image", &k, spec)
            };
            let mut c1 = on_tree(&d, "xi1", "cat /marker", frozen.clone());
            c1.spec.artifacts = vec![art(&d)].into();
            let mut c2 = on_tree(&d, "xi2", "cat /marker; true", frozen.clone());
            c2.spec.artifacts = vec![art(&d)].into();
            d.submit(c1);
            d.submit(c2);
            for id in ["xi1", "xi2"] {
                let (_, r) = d.done(id).await;
                let log = String::from_utf8_lossy(&d.hub_log(b, id)).into_owned();
                passed(&r, &log);
                assert!(log.lines().any(|l| l == "built-here"), "{log}");
            }
            let labelled = sh(
                b,
                "r1",
                &format!(
                    "podman images --filter label=org.drgnx.artifact={} --format '{{{{.ID}}}}' | sort -u | wc -l",
                    k.0
                ),
            );
            assert_eq!(labelled, "1", "one image built for two consumers");
            d.end(b).await;
        })
    }).unwrap();
    }

    /// [C] A tree whose image inputs changed never runs on the image of the older tree: its key differs, so it is
    /// built again, and its job sees the new Containerfile, while the older image stays under its own label.
    /// (The plan's registry holding only the older tag reaches the same place: no digest for the new key.)
    #[test]
    #[ignore = "fleet"]
    fn a_tree_whose_image_inputs_changed_never_runs_on_the_registrys_older_image() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
        // both trees frozen outside the runtime: the freeze runs its own
        let base = "registry.fedoraproject.org/fedora:45";
        let dir = tempfile::tempdir().unwrap();
        let trees: Vec<_> = [("old", key('2')), ("new", key('3'))]
            .into_iter()
            .map(|(marker, k)| {
                let containerfile = format!("FROM {base}\nRUN echo {marker} > /marker\n");
                (k, tree(b, dir.path(),&[("Containerfile", &containerfile)]))
            })
            .collect();
        saman::block_on_current(async move {
            let mut d = Drill::new(b, "artr", "r1", "dedicated");
            d.sends_trees = true;
            d.link().await;
            let mut seen = vec![];
            for (n, (k, frozen)) in trees.into_iter().enumerate() {
                let mut spec = d.job("xbuild", "true", &[]).spec;
                spec.derived.build = Some(image_build(&k, None));
                spec.tree = frozen.0.worktree.clone();
                let id = format!("xr{n}");
                let mut c = on_tree(&d, &id, &format!("cat /marker; echo run{n}"), frozen);
                c.spec.artifacts = vec![uses("ci", "image", "image", &k, spec)].into();
                let (r, log) = run(b, &mut d, c).await;
                passed(&r, &log);
                seen.push(
                    log.lines()
                        .find(|l| *l == "old" || *l == "new")
                        .map(String::from),
                );
            }
            assert_eq!(seen, [Some("old".into()), Some("new".into())]);
            // the runner's store holds other rows' images too: count the two keys' own
            let ids: Vec<String> = [key('2'), key('3')]
                .iter()
                .map(|k| {
                    sh(
                        b,
                        "r1",
                        &format!(
                            "podman images --filter label=org.drgnx.artifact={} --format '{{{{.ID}}}}' | sort -u",
                            k.0
                        ),
                    )
                })
                .collect();
            assert!(
                ids.iter().all(|i| !i.is_empty() && !i.contains('\n')) && ids[0] != ids[1],
                "each key has its own image: {ids:?}"
            );
            d.end(b).await;
        })
    }).unwrap();
    }

    /// [C] An image digest the project's allow-list lacks waits `not allowed`, with the command that allows it, and
    /// holds nothing; once the user allows it the runner pulls by that digest (here the registry is a name that does
    /// not resolve, so the pull fails and the consumer ends as infra naming the artifact).
    #[test]
    #[ignore = "fleet"]
    fn an_image_digest_waits_not_allowed_until_the_user_allows_it() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let mut d = Drill::new(b, "arta", "r1", "dedicated");
                d.link().await;
                let digest = format!("sha256:{}", "d".repeat(64));
                let k = key('4');
                let mut spec = d.job("xbuild", "true", &[]).spec;
                spec.derived.build = Some(image_build(&k, Some(&digest)));
                let mut c = d.job("xal1", "true", &[]);
                c.spec.artifacts = vec![uses("ci", "image", "image", &k, spec)].into();
                let project = c.spec.project.clone();
                d.submit(c);
                // the consumer is held on r1, the one runner, and its image is made there
                let build = ratatoskr::runners::queue::artifact_build_id(
                    &project.0,
                    &k.0,
                    forseti::artifact::variant_of("image", Role::Author),
                    "r1",
                );
                let why = d
                    .drive("the build job waits not allowed", |q, _, _| {
                        q.row_on_owner(&build)
                            .and_then(|r| r.waiting)
                            .filter(|w| w.contains("jobs allow p image"))
                    })
                    .await;
                assert!(why.contains(&digest), "{why}");
                assert_eq!(d.q.row_on_owner(&build).unwrap().machine, None);
                d.q.set_allow_on_owner(&"p".into(), "image", &digest, true)
                    .unwrap();
                let (_, result) = d.done("xal1").await;
                assert!(result["verdict"].get("Infra").is_some(), "{result}");
                d.end(b).await;
            })
        })
        .unwrap()
    }

    /// [C] `ptrace` gives a job `CAP_SYS_PTRACE` only on a runner whose user enabled it for the project: the job that
    /// names it has the capability, the one that doesn't has not.
    #[test]
    #[ignore = "fleet"]
    fn ptrace_adds_only_the_ptrace_capability_on_a_runner() {
        if !row_in_own_home!() {
            return;
        }
        saman::entry(|b| saman::Executor::new(2).unwrap().block_on(async move {
            let mut d = Drill::new(b, "artp", "r1", "dedicated");
            d.features = vec!["p:ptrace".into()];
            d.link().await;
            d.q.set_enabled_on_owner("r1", BTreeSet::from([(Feature::Ptrace, "p".into())]));
            let script = "v=$(sed -n 's/^CapEff:\\t//p' /proc/self/status); echo ptrace $(( (0x$v >> 19) & 1 ))";
            let mut with = d.job("xp1", script, &[]);
            with.spec.features = vec!["ptrace".into()];
            let (r, log) = run(b, &mut d, with).await;
            passed(&r, &log);
            assert!(log.lines().any(|l| l == "ptrace 1"), "{log}");
            // another command: a job's time box comes from the history of its command, and xp1's is short
            let without = d.job("xp2", &format!("{script}; true"), &[]);
            let (r, log) = run(b, &mut d, without).await;
            passed(&r, &log);
            assert!(log.lines().any(|l| l == "ptrace 0"), "{log}");
            d.end(b).await;
        }))
        .unwrap()
    }
}
