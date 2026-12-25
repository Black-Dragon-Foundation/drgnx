//! Fleet rows for `sleipnir serve`: the hub's side, over real SSH to a real `serve` in a fake runner (`test/runners/`).
//! They run in the fleet's harness, never on a developer's machine:
//!
//! ```text
//! cargo test -p sleipnir --features test-hooks --test fleet_serve --no-run
//! fleet.sh up --runners 2 --no-linger-on 2
//! DRGNX_FLEET_TEST_BIN=<the test binary> fleet.sh test --test-threads=1 serve::
//! ```
//!
//! `fleet.sh test` copies the `sleipnir` binary into the fleet's share; each row installs it into its own runner
//! root as a bundle and runs `serve` from there. Runner 1 lingers, runner 2 doesn't. Every row is [C]: a real child
//! (`serve`, and the jobs it starts) announces its state in frames or files, and the test waits on that state; a job
//! that must stay running parks on a FIFO in its container until the test writes to it.
#![cfg(target_os = "linux")]

use draugr::StdChild as Child;
use forseti::{Expect, JobSpec, JobTrust, Kind, Lane, Priority, Range, Weight};
use hofr::{AttemptInfo, AttemptState, Frame, FrameReader, FrameWriter, JobRef, Nonce};
use std::collections::BTreeMap;
use std::io::BufReader;
use std::path::PathBuf;
use std::process::ChildStdin;

#[path = "../support/mod.rs"]
mod support;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

/// The bundle name of the binary under test.
const BUNDLE: &str = "test";
/// How long a row waits on any one announced state before it fails.
const WAIT: u64 = 120;

fn ssh_config() -> String {
    format!("{}/.ssh/config", stig::var(stig::HOME_VAR).unwrap())
}

/// `ssh RUNNER ARGS…`.
fn ssh(runner: &str, args: &[&str]) -> draugr::Spec {
    let mut all = vec!["-F", "", "-o", "BatchMode=yes", runner];
    let config = ssh_config();
    all[1] = &config;
    all.extend_from_slice(args);
    support::spec("ssh", &all, &[])
}

/// Runs SCRIPT on RUNNER as `runner`; its stdout, and whether it succeeded.
fn sh_status(b: &saman::Blocking, runner: &str, script: &str) -> (bool, Vec<u8>) {
    let out = support::run(b, ssh(runner, &[script]));
    if !out.status.success() {
        annall::eline!("{runner}: {script}: {}", out.stderr_text().trim());
    }
    (out.status.success(), out.stdout)
}

/// Runs SCRIPT on RUNNER; its stdout, trimmed. Panics when it fails.
fn sh(b: &saman::Blocking, runner: &str, script: &str) -> String {
    let (ok, out) = sh_status(b, runner, script);
    assert!(ok, "{runner}: {script}");
    String::from_utf8_lossy(&out).trim().to_string()
}

/// The machine `serve` admits on in these rows: a fake runner's `/proc/pressure`, `/proc/meminfo` and disk are its
/// host's, so a busy or nearly full host would refuse a row's offer. The test build reads these figures instead
/// (`probe::TEST_MACHINE`), under the profile's limits as they are.
const QUIET_MACHINE: &str = r#"{
"disk_free_gb": 100, "disk_total_gb": 200, "mem_available_mib": 8192}"#;

/// A fresh runner root at ~/NAME on RUNNER with the binary under test installed as each of BUNDLES, and the quiet
/// machine's figures; its path.
fn root(b2: &saman::Blocking, runner: &str, name: &str, bundles: &[&str]) -> String {
    let home = sh(b2, runner, "echo $HOME");
    root_in(b2, runner, &home, name, bundles)
}

/// [`root`] at BASE/NAME.
fn root_in(b2: &saman::Blocking, runner: &str, base: &str, name: &str, bundles: &[&str]) -> String {
    let share =
        stig::var("DRGNX_FLEET_SHARE").expect("DRGNX_FLEET_SHARE: run through fleet.sh test");
    assert!(
        eitri::fs::present(b2, PathBuf::from(&share).join("sleipnir")),
        "fleet.sh test puts sleipnir in the share"
    );
    let root = format!("{base}/{name}");
    let mut script = format!("rm -rf {root} && mkdir -p {root}/bin");
    for b in bundles {
        script += &format!(
            " && mkdir {root}/bin/{b} && cp /fleet/share/sleipnir {root}/bin/{b}/sleipnir"
        );
    }
    script += &format!(" && printf %s '{QUIET_MACHINE}' > {root}/test-machine.json");
    sh(b2, runner, &script);
    root
}

/// The fake runner's base image, by digest, as an allow-list holds it.
fn image(b: &saman::Blocking, runner: &str) -> String {
    let d = sh(
        b,
        runner,
        "podman image inspect registry.fedoraproject.org/fedora:45 --format '{{.Digest}}'",
    );
    format!("registry.fedoraproject.org/fedora@{d}")
}

fn jr(job: &str, n: u8) -> JobRef {
    JobRef {
        job: job.into(),
        attempt: 1,
        nonce: Nonce([n; 16]),
    }
}

fn spec(script: &str) -> JobSpec {
    JobSpec {
        os: Default::default(),
        name: "fleet".into(),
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
        timeout_s: 600,
        restartable: true,
        writes_tree: false,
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
        trust: JobTrust::Private,
        keys: vec![],
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: Default::default(),
    }
}

/// A job that prints `started`, parks until the test writes to its FIFO ([`release`]), prints `released` and ends.
const PARKED: &str = "echo started; mkfifo /tmp/gate; read x < /tmp/gate; echo released";

/// Lets the parked container of job ID's first attempt (prefix PREFIX) go on.
fn release(b: &saman::Blocking, runner: &str, prefix: &str, id: &str) {
    sh(
        b,
        runner,
        &format!("podman exec {prefix}-{id}_1 sh -c 'echo go > /tmp/gate'"),
    );
}

/// One control channel: `ssh RUNNER <root>/bin/<bundle>/sleipnir serve …`, its frames read on a thread.
struct Link {
    child: Child,
    w: Arc<Mutex<Option<FrameWriter<ChildStdin>>>>,
    rx: Receiver<Frame>,
    /// Every log byte received, per job, by offset.
    logs: BTreeMap<String, Vec<(u64, Vec<u8>)>>,
    hub: String,
}

impl Link {
    fn open(
        b2: &saman::Blocking,
        runner: &str,
        root: &str,
        bundle: &str,
        hub: &str,
        prefix: &str,
    ) -> Link {
        let serve = format!(
            "{root}/bin/{bundle}/sleipnir serve --root {root} --prefix {prefix} --hub-id {hub}"
        );
        let mut child = support::start(
            b2,
            &ssh(runner, &[&serve]),
            true,
            draugr::Redirect::Pipe,
            draugr::Redirect::Inherit,
        );
        let out = child.stdout.take().unwrap();
        let w = Arc::new(Mutex::new(Some(FrameWriter::new(
            child.stdin.take().unwrap(),
        ))));
        let (tx, rx) = mpsc::channel();
        let pong = w.clone();
        saman::spawn_thread("fleet-link", move |_b| {
            let mut r = FrameReader::new(BufReader::new(out));
            while let Ok(Some(f)) = r.read() {
                // the hub answers the runner's ping, as the link does, so an idle row's link stays up
                if let Frame::Ping { at, ms } = f
                    && let Some(w) = saman::lock(&pong).as_mut()
                {
                    // a link already cut has nobody to answer
                    drop(w.write(&Frame::Pong {
                        at,
                        ms,
                        now_ms: 0,
                        slow: None,
                        watch: None,
                    }));
                }
                if tx.send(f).is_err() {
                    break;
                }
            }
        })
        .unwrap();
        Link {
            child,
            w,
            rx,
            logs: BTreeMap::new(),
            hub: hub.into(),
        }
    }

    fn send(&mut self, f: &Frame) {
        saman::lock(&self.w)
            .as_mut()
            .expect("the channel is open")
            .write(f)
            .unwrap();
    }

    /// The first frame PICK takes, within the wait; the log bytes of every frame before it are kept. A channel that
    /// ends first fails the row at once.
    fn next<T>(&mut self, what: &str, mut pick: impl FnMut(&Frame) -> Option<T>) -> T {
        let (rx, logs) = (&self.rx, &mut self.logs);
        skuld::wait_until(what, WAIT, || {
            loop {
                let f = match rx.try_recv() {
                    Ok(f) => f,
                    Err(mpsc::TryRecvError::Empty) => return None,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        panic!("the channel ended while waiting for {what}")
                    }
                };
                keep_log(logs, &f);
                if let Some(v) = pick(&f) {
                    return Some(v);
                }
            }
        })
    }

    /// The log of JOB as received: the bytes in order, each frame starting where the last ended.
    fn log(&self, job: &str) -> Vec<u8> {
        let mut out = vec![];
        for (offset, bytes) in self.logs.get(job).map(Vec::as_slice).unwrap_or(&[]) {
            assert_eq!(*offset, out.len() as u64, "log frames out of order");
            out.extend_from_slice(bytes);
        }
        out
    }

    /// The machine's role (`dedicated`, as the hub sends it from the runner's record) and the default sizing, then
    /// `hello`, and the runner's answer: linger, its attempts, its bundle.
    fn hello(&mut self) -> (bool, Vec<AttemptInfo>, String) {
        let hub = self.hub.clone();
        self.send(&Frame::Machine {
            role: forseti::MachineRole::Dedicated,
            sizing: Box::default(),
        });
        self.send(&Frame::Hello {
            version: hofr::PROTO_VERSION,
            hub_id: hub,
        });
        self.next("hello-ok", |f| match f {
            Frame::HelloOk {
                linger,
                attempts,
                bundle,
                ..
            } => Some((*linger, attempts.clone(), bundle.clone())),
            _ => None,
        })
    }

    /// Offers R running SCRIPT in IMAGE, then starts it once admitted; returns at `started`.
    fn run(&mut self, r: &JobRef, image: &str, script: &str) {
        self.offer(r, script);
        self.start(r, image);
    }

    /// Offers R running SCRIPT; returns once it is admitted. (Admission counts the gap since the last start, so a
    /// row that starts two jobs at once admits both first.)
    fn offer(&mut self, r: &JobRef, script: &str) {
        assert_eq!(self.asked(r, &spec(script)), Ok(()), "{r:?}");
    }

    /// Offers R (SPEC), again at each `state` after a refusal, as the hub does: a folder may still merge the build before.
    fn offer_when_free(&mut self, r: &JobRef, spec: &JobSpec) {
        let mut last = String::new();
        for _ in 0..20 {
            match self.asked(r, spec) {
                Ok(()) => return,
                Err(why) => last = why,
            }
            self.next("a state after the refusal", |f| {
                matches!(f, Frame::State { .. }).then_some(())
            });
        }
        panic!("{r:?} is refused every time: {last}");
    }

    /// The runner's answer to an offer of R (SPEC): admitted, or why not.
    fn asked(&mut self, r: &JobRef, spec: &JobSpec) -> Result<(), String> {
        self.send(&Frame::Job {
            r: r.clone(),
            spec: Box::new(spec.clone()),
            priority: Priority::P3,
            input_key: String::new(),
            head: None,
            expected: None,
            est: Default::default(),
        });
        self.next("admit or refuse", |f| match f {
            Frame::Admit { r: a, .. } if a == r => Some(Ok(())),
            Frame::Refuse { r: a, why, .. } if a == r => Some(Err(why.clone())),
            _ => None,
        })
    }

    /// Offers R (SPEC) and starts it in IMAGE; returns at `started`. A start that is given back, as its output folder still
    /// merges the build before, is offered again when the runner says `outputs-free`, as the hub does.
    fn run_when_free(&mut self, r: &JobRef, image: &str, spec: &JobSpec) {
        let mut last = String::new();
        for _ in 0..5 {
            self.offer_when_free(r, spec);
            match self.begun(r, image) {
                Ok(()) => return,
                Err(why) => last = why,
            }
            self.next("outputs-free after the give-back", |f| {
                matches!(f, Frame::OutputsFree { .. }).then_some(())
            });
        }
        panic!("{r:?} is given back every time: {last}");
    }

    /// Starts the admitted R in IMAGE; returns at `started`. One that is given back fails the row.
    fn start(&mut self, r: &JobRef, image: &str) {
        assert_eq!(self.begun(r, image), Ok(()), "{r:?} is given back");
    }

    /// The runner's answer to the start of the admitted R in IMAGE: started, or why it was given back.
    fn begun(&mut self, r: &JobRef, image: &str) -> Result<(), String> {
        self.send(&Frame::Start {
            r: r.clone(),
            image: Some(image.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: "exit".into(),
        });
        self.next("started", |f| match f {
            Frame::Started { r: a, .. } if a == r => Some(Ok(())),
            Frame::Refuse { r: a, why, .. } if a == r => Some(Err(why.clone())),
            Frame::Finished { r: a, result } if a == r => {
                panic!("{r:?} finished instead of starting: {result}")
            }
            _ => None,
        })
    }

    /// R's `finished` result.
    fn finished(&mut self, r: &JobRef) -> serde_json::Value {
        self.next("finished", |f| match f {
            Frame::Finished { r: a, result } if a == r => Some(result.clone()),
            _ => None,
        })
    }

    /// Waits until JOB's log, as received, shows TEXT. A job that ends without it fails the row at once, with its result
    /// and its log.
    fn log_until(&mut self, job: &str, text: &str) {
        let what = format!("{job}'s log to show {text:?}");
        loop {
            let log = String::from_utf8_lossy(&self.log(job)).into_owned();
            if log.contains(text) {
                return;
            }
            let ended = self.next(&what, |f| match f {
                Frame::Log { r, .. } if r.job == job => Some(None),
                Frame::Finished { r, result } if r.job == job => Some(Some(result.clone())),
                _ => None,
            });
            if let Some(result) = ended {
                panic!("{job} ended without {text:?}: {result}\n{log}");
            }
        }
    }

    /// `bye`, its answer, and the process's end.
    fn bye(mut self) {
        self.send(&Frame::Bye { why: "test".into() });
        self.next("bye", |f| matches!(f, Frame::Bye { .. }).then_some(()));
        self.wait_exit();
    }

    /// The local end of the channel closes (EOF for `serve`); the process ends.
    fn close(mut self) {
        drop(saman::lock(&self.w).take());
        self.wait_exit();
    }

    fn wait_exit(&mut self) {
        let child = &mut self.child;
        skuld::wait_until("serve to exit", WAIT, || child.try_wait().unwrap());
    }
}

impl Drop for Link {
    /// The channel is cut: ssh killed, so `serve` gets an EOF without `bye`.
    fn drop(&mut self) {
        // already gone is as good as killed
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// Keeps a `log` frame's bytes in LOGS, by job and offset.
fn keep_log(logs: &mut BTreeMap<String, Vec<(u64, Vec<u8>)>>, f: &Frame) {
    if let Frame::Log {
        r, offset, bytes, ..
    } = f
    {
        logs.entry(r.job.clone())
            .or_default()
            .push((*offset, bytes.clone()));
    }
}

fn verdict(result: &serde_json::Value) -> &str {
    result["verdict"].as_str().unwrap_or("?")
}

mod serve {
    use super::*;

    /// [C] After the channel is cut while a job runs, a new `serve` lists the attempt at `hello` (job, attempt, nonce,
    /// running, its log offset), and attaching streams its log and its result.
    #[test]
    #[ignore = "fleet"]
    fn hello_lists_running_attempts_after_a_reconnect() {
        saman::entry(|b2| {
            let (r1, prefix) = ("r1", "fsrc");
            let root = root(b2, r1, "fs-reconnect", &[BUNDLE]);
            let img = image(b2, r1);
            let mut a = Link::open(b2, r1, &root, BUNDLE, "hubrc", prefix);
            let (_, attempts, _) = a.hello();
            assert!(attempts.is_empty(), "{attempts:?}");
            let r = jr("j1", 1);
            a.run(&r, &img, PARKED);
            a.log_until("j1", "started\n");
            drop(a);
            let mut b = Link::open(b2, r1, &root, BUNDLE, "hubrc", prefix);
            let (_, attempts, _) = b.hello();
            assert_eq!(attempts.len(), 1, "{attempts:?}");
            assert_eq!(
                (&attempts[0].r, attempts[0].state),
                (&r, AttemptState::Running)
            );
            assert!(attempts[0].log_offset >= "started\n".len() as u64);
            release(b2, r1, prefix, "j1");
            b.send(&Frame::Attach {
                r: r.clone(),
                log_offset: 0,
            });
            let result = b.finished(&r);
            assert_eq!(verdict(&result), "Pass", "{result}");
            let log = String::from_utf8_lossy(&b.log("j1")).into_owned();
            assert!(
                log.contains("started\n") && log.contains("released\n"),
                "{log}"
            );
            b.send(&Frame::Done { r });
            b.bye();
        })
        .unwrap();
    }

    /// [C] (the allocator design, 5.3.5) A machine that is short of memory pauses a job and does not end it, on a real cgroup:
    /// the younger of two jobs holds 300 MiB of its own, its cgroup is frozen, and that memory goes to swap; when the
    /// memory is there again the job goes on, reads what it wrote, and passes. Its slice has the weights of its priority.
    /// The shortage is the machine frame's reserve: more than the machine has.
    #[test]
    #[ignore = "fleet"]
    fn a_paused_jobs_memory_goes_to_swap_and_it_goes_on_and_passes() {
        const HOLDS: &str = "head -c 314572800 /dev/zero | tr '\\0' x > /tmp/held; echo started; mkfifo /tmp/gate; \
             read x < /tmp/gate; test \"$(tr -d x < /tmp/held | wc -c)\" = 0 && test \"$(wc -c < /tmp/held)\" = 314572800";
        // with ACTS each window is one at the shortage's target while the memory is short; no other rule acts
        let machine = |reserve_mib: u64, acts: bool| {
            let mut sizing = forseti::SizingSettings {
                dedicated_reserve_mib: reserve_mib,
                ..Default::default()
            };
            let always =
                std::collections::BTreeMap::from([(forseti::control::Signal::MemFullWork, 0.0)]);
            sizing.control.dedicated.hold = always.clone();
            sizing.control.dedicated.shed = if acts { always } else { Default::default() };
            sizing.control.dedicated.slow.clear();
            Frame::Machine {
                role: forseti::MachineRole::Dedicated,
                sizing: Box::new(sizing),
            }
        };
        saman::entry(|b| {
            let (r1, prefix) = ("r1", "fspau");
            // the tree's layer: an overlay's upper can't be on the fake runner's own overlay
            let base = sh(
                b,
                r1,
                "test -w /fleet/storage && echo /fleet/storage || echo /tmp",
            );
            let root = root_in(b, r1, &base, "fs-pause", &[BUNDLE]);
            let img = image(b, r1);
            let mut a = Link::open(b, r1, &root, BUNDLE, "hubpa", prefix);
            a.hello();
            let (old, young) = (jr("other", 1), jr("held", 2));
            a.offer_when_free(&old, &spec(PARKED));
            a.start(&old, &img);
            let mut holds = spec(HOLDS);
            holds.mem_mib = Range {
                min: 64,
                max: 1024,
            };
            a.offer_when_free(&young, &holds);
            a.start(&young, &img);
            a.log_until("other", "started\n");
            a.log_until("held", "started\n");
            let of_slice = |file: &str| {
                let slice = "$(systemctl --user show -p ControlGroup --value drgnx-runner-work-held_1.slice)";
                sh(
                    b,
                    r1,
                    &format!("f=/sys/fs/cgroup{slice}/{file}; [ ! -e $f ] || cat $f"),
                )
            };
            assert_eq!(of_slice("cpu.weight"), "20");
            // a disk weight has the file of the scheduler that reads it, or none
            for file in ["io.weight", "io.bfq.weight"] {
                let w = of_slice(file);
                assert!(w.is_empty() || w == "default 20", "{file}: {w:?}");
            }

            a.send(&machine(1_000_000, true));
            a.send(&Frame::JobWaiting {
                yes: true,
                head: None,
                disk_mib: None,
            });
            let frozen = a.next("the pause", |f| match f {
                Frame::Froze { r, signal, .. } => Some((r.clone(), *signal)),
                Frame::Finished { r, result } => panic!("{r:?} ended: {result}"),
                _ => None,
            });
            assert_eq!(
                frozen,
                (young.clone(), Some(forseti::control::Signal::MemFullWork))
            );
            // the machine stays short by that reserve, whatever a reclaim frees: from here on only the reclaim goes on, and no
            // window ends the paused job for the shortage that stays
            a.send(&machine(1_000_000, false));
            assert!(of_slice("cgroup.events").contains("populated 1"));
            skuld::wait_until("200 MiB of the paused job to be in swap", WAIT, || {
                let swapped: u64 = of_slice("memory.swap.current").parse().unwrap();
                (swapped >= 200 << 20).then_some(())
            });
            // and the runner's own reclaim took it there, not the pressure of the machine that the fake runner is on
            let stat = of_slice("memory.stat");
            let pages: u64 = stat
                .lines()
                .find_map(|l| l.strip_prefix("pgsteal_proactive "))
                .unwrap_or_else(|| panic!("no pages of a reclaim that was asked for: {stat}"))
                .parse()
                .unwrap();
            assert!(pages * 4096 >= 200 << 20, "{pages} pages: {stat}");

            a.send(&machine(0, false));
            a.next("the job to go on", |f| match f {
                Frame::Thawed { r, .. } if *r == young => Some(()),
                Frame::Finished { r, result } => panic!("{r:?} ended: {result}"),
                _ => None,
            });
            for (r, job) in [(&young, "held"), (&old, "other")] {
                release(b, r1, prefix, job);
                let result = a.finished(r);
                assert_eq!(verdict(&result), "Pass", "{result}");
                a.send(&Frame::Done { r: r.clone() });
            }
            a.bye();
        })
        .unwrap();
    }

    /// [C] A job's executor and `serve` are both killed while the job's layers are mounted: nothing of theirs unmounts. The
    /// next `serve` does it by the records (the pool's record for the output's layer, the attempt's folder for the tree's):
    /// no mount and no container is left, the dead job's layer is gone with what it wrote, and the folder under it keeps
    /// the build before.
    #[test]
    #[ignore = "fleet"]
    fn a_restart_unmounts_the_layers_of_a_job_whose_executor_died() {
        saman::entry(|b| {
            let (r1, prefix) = ("r1", "fsrm");
            // an overlay's upper can't be on the fake runner's own overlay: its storage volume, or its tmpfs
            let base = sh(
                b,
                r1,
                "test -w /fleet/storage && echo /fleet/storage || echo /tmp",
            );
            let root = root_in(b, r1, &base, "fs-restart", &[BUNDLE]);
            let img = image(b, r1);
            let builds = |script: &str| {
                let mut s = spec(script);
                s.derived.outputs = vec![forseti::OutputDecl {
                    name: "target".into(),
                    path: "target".into(),
                    point: forseti::Point::Env("OUT_DIR".into()),
                    mtime: true,
                    reuse: forseti::Reuse::Always,
                    trim: Default::default(),
                }];
                s.derived.outputs_share = "compiled".into();
                s
            };
            let mounts = || {
                sh(
                    b,
                    r1,
                    &format!(
                        "podman unshare cat /proc/self/mountinfo | cut -d' ' -f5 | grep '^{root}/.*[.]mnt$' || true"
                    ),
                )
            };
            let containers = || {
                sh(
                    b,
                    r1,
                    &format!("podman ps -a --filter name=^{prefix}- --format '{{{{.Names}}}}'"),
                )
            };
            // how many files of this name the runner folder holds, in every layer and folder, not through a mount (`-xdev`:
            // a mounted layer shows its file a second time); a merge or a removal that
            // runs may take a folder away under `find`, which is no failure here
            let files = |name: &str| {
                sh(
                    b,
                    r1,
                    &format!("podman unshare find {root} -xdev -type f -name {name} 2>/dev/null | wc -l"),
                )
            };
            let mut a = Link::open(b, r1, &root, BUNDLE, "hubrm", prefix);
            a.hello();
            let j1 = jr("m1", 8);
            a.offer_when_free(&j1, &builds("echo one > $OUT_DIR/built-one"));
            a.start(&j1, &img);
            assert_eq!(verdict(&a.finished(&j1)), "Pass");
            a.send(&Frame::Done { r: j1 });
            let j2 = jr("m2", 9);
            a.run_when_free(
                &j2,
                &img,
                &builds(&format!(
                    "test -e $OUT_DIR/built-one && echo two > $OUT_DIR/built-two && {PARKED}"
                )),
            );
            a.log_until("m2", "started\n");
            let up = mounts();
            assert!(
                up.lines().any(|m| m.contains("/jobs/m2.1/tree.")),
                "the tree's layer is mounted: {up}"
            );
            assert!(
                up.lines().any(|m| m.contains("/layers/")),
                "the output's layer is mounted: {up}"
            );
            assert_eq!(files("built-two"), "1", "the job wrote in its layer");

            // `serve` first, so that it sees no end of the job; the brackets keep the pattern off this shell's own line
            sh(
                b,
                r1,
                &format!("pkill -KILL -f '^{root}/bin/{BUNDLE}/sleipnir [s]erve'"),
            );
            a.wait_exit();
            drop(a);
            let unit = format!("{prefix}-m2-1.service");
            sh(b, r1, &format!("systemctl --user kill -s KILL {unit}"));
            skuld::wait_until("the job's unit to end", WAIT, || {
                (!sh_status(b, r1, &format!("systemctl --user is-active -q {unit}")).0)
                    .then_some(())
            });
            assert_eq!(mounts(), up, "nothing unmounts them before the restart");

            let mut c = Link::open(b, r1, &root, BUNDLE, "hubrm", prefix);
            c.hello();
            skuld::wait_until("no mount of the dead job", WAIT, || {
                mounts().is_empty().then_some(())
            });
            skuld::wait_until("no container of the dead job", WAIT, || {
                containers().is_empty().then_some(())
            });
            skuld::wait_until("the dead job's layer to go", WAIT, || {
                (files("built-two") == "0").then_some(())
            });
            assert_eq!(files("built-one"), "1", "the build before stays");
            c.bye();
        })
        .unwrap();
    }

    /// [C] `serve` ends at `bye` and at an EOF; afterwards nothing of ours is enabled or running, and nothing was
    /// written outside the runner root but podman's own storage.
    #[test]
    #[ignore = "fleet"]
    fn exits_at_eof_and_leaves_no_unit_enabled() {
        saman::entry(|b2| {
        let (r1, prefix) = ("r1", "fseof");
        let root = root(b2, r1, "fs-eof", &[BUNDLE]);
        let img = image(b2, r1);
        let enabled = "systemctl --user list-unit-files --state=enabled --no-legend --plain";
        let before = sh(b2, r1, enabled);
        sh(b2, r1, "touch /tmp/fs-eof-marker");
        let mut a = Link::open(b2, r1, &root, BUNDLE, "hubeof", prefix);
        a.hello();
        let r = jr("e1", 2);
        a.run(&r, &img, "echo hi");
        let result = a.finished(&r);
        assert_eq!(verdict(&result), "Pass", "{result}");
        a.send(&Frame::Done { r });
        a.bye();
        let mut b = Link::open(b2, r1, &root, BUNDLE, "hubeof", prefix);
        b.hello();
        b.close();
        assert_eq!(sh(b2, r1, enabled), before, "a unit was enabled");
        assert_eq!(
            sh(b2,
                r1,
                &format!("systemctl --user list-units --all --no-legend --plain '{prefix}-*'")
            ),
            "",
            "a unit of ours is still loaded"
        );
        assert_eq!(
            sh(b2,
                r1,
                &format!("podman ps -a --filter name=^{prefix}- --format '{{{{.Names}}}}'")
            ),
            "",
            "a container of ours is left"
        );
        let outside = sh(b2,
            r1,
            &format!(
                "find $HOME -newer /tmp/fs-eof-marker -not -path '{root}' -not -path '{root}/*' \
             -not -path \"$HOME/.local/share/containers*\" -not -path \"$HOME/.cache*\" -not -path \"$HOME\" \
             -not -path \"$HOME/.local\" -not -path \"$HOME/.local/share\""
            ),
        );
        assert_eq!(outside, "", "written outside the runner root");
        // no file is shared between schedulers: another program counts only through `MemAvailable`
        assert!(
            !sh_status(b2, r1, "test -e $XDG_RUNTIME_DIR/forseti").0,
            "a reservation file was written"
        );
    }).unwrap();
    }

    /// [C] Two hubs share one runner root and prefix. Neither removes the other's containers or job folders; each
    /// removes its own ended ones; each lists only its own attempts; a running job of one writes no reservation file
    /// while the other admits.
    #[test]
    #[ignore = "fleet"]
    fn two_hubs_on_one_runner_never_clean_each_other() {
        saman::entry(|b2| {
        let (r1, prefix) = ("r1", "fstw");
        let root = root(b2, r1, "fs-two", &[BUNDLE]);
        let img = image(b2, r1);
        let exists = |what: &str| sh_status(b2, r1, what).0;
        let ctr = |name: &str| format!("podman container exists {prefix}-{name}");
        let mut a = Link::open(b2, r1, &root, BUNDLE, "hubA", prefix);
        a.hello();
        let (a1, a2) = (jr("a1", 3), jr("a2", 4));
        a.offer(&a1, PARKED);
        a.offer(&a2, "echo a2");
        a.start(&a1, &img);
        a.log_until("a1", "started\n");
        a.start(&a2, &img);
        assert_eq!(verdict(&a.finished(&a2)), "Pass");
        // A's a2 is finished, not collected, and old; and an ended container of each hub, with the shared prefix
        sh(b2,
            r1,
            &format!("touch -d '2 days ago' {root}/jobs/a2.1/attempt.json"),
        );
        sh(b2,
            r1,
            &format!(
                "podman create -q --name {prefix}-za --label drgnx.runner=hubA {img} true >/dev/null && \
             podman create -q --name {prefix}-zb --label drgnx.runner=hubB {img} true >/dev/null"
            ),
        );
        assert!(
            !exists("test -e $XDG_RUNTIME_DIR/forseti"),
            "A's running job wrote a reservation file"
        );

        let mut b = Link::open(b2, r1, &root, BUNDLE, "hubB", prefix);
        let (_, attempts, _) = b.hello();
        assert!(attempts.is_empty(), "B lists A's attempts: {attempts:?}");
        let b1 = jr("b1", 5);
        b.run(&b1, &img, "echo b1");
        assert_eq!(verdict(&b.finished(&b1)), "Pass");
        b.send(&Frame::Done { r: b1 });
        // frames are handled in order: the pong comes after `done`'s cleanup
        b.send(&Frame::Ping {
            at: 777,
            ms: 777_000,
        });
        b.next("the pong after B's cleanup", |f| {
            matches!(f, Frame::Pong { at: 777, ms: 777_000, now_ms, .. } if *now_ms > 0)
                .then_some(())
        });
        b.bye();
        // B cleaned its own and nothing of A's
        assert!(!exists(&ctr("zb")), "B's ended container stayed");
        assert!(
            !exists(&format!("test -e {root}/jobs/b1.1")),
            "B's collected folder stayed"
        );
        assert!(exists(&ctr("za")), "B removed A's ended container");
        assert!(exists(&ctr("a1_1")), "B removed A's running container");
        assert!(exists(&format!("test -e {root}/jobs/a1.1")));
        assert!(
            exists(&format!("test -e {root}/jobs/a2.1")),
            "B removed A's old folder"
        );

        // A's job ends: A cleans its own
        release(b2, r1, prefix, "a1");
        assert_eq!(verdict(&a.finished(&a1)), "Pass");
        a.next("state after A's cleanup", |f| {
            matches!(f, Frame::State { .. }).then_some(())
        });
        assert!(!exists(&ctr("za")), "A's ended container stayed");
        assert!(
            !exists(&format!("test -e {root}/jobs/a2.1")),
            "A's old folder stayed"
        );
        assert!(
            exists(&format!("test -e {root}/jobs/a1.1")),
            "A's uncollected folder went"
        );
        a.send(&Frame::Done { r: a1 });
        a.bye();
    }).unwrap();
    }

    /// [C] A new hub's `serve` (another bundle) keeps the old bundle while an attempt the old one started still runs
    /// from it, reattaches that attempt by its nonce, and drops the old bundle once nothing runs from it.
    #[test]
    #[ignore = "fleet"]
    fn an_update_keeps_the_old_bundle_while_its_jobs_run() {
        saman::entry(|b| {
            let (r1, prefix) = ("r1", "fsup");
            let root = root(b, r1, "fs-update", &["old", BUNDLE]);
            // the hub copied the new bundle after the old one
            sh(b, r1, &format!("touch -d '1 hour ago' {root}/bin/old"));
            let img = image(b, r1);
            let mut old = Link::open(b, r1, &root, "old", "hubup", prefix);
            let (_, _, bundle) = old.hello();
            assert_eq!(bundle, "old");
            let r = jr("u1", 6);
            old.run(&r, &img, PARKED);
            old.log_until("u1", "started\n");
            drop(old);
            let mut new = Link::open(b, r1, &root, BUNDLE, "hubup", prefix);
            let (_, attempts, bundle) = new.hello();
            assert_eq!(bundle, BUNDLE);
            assert_eq!(
                attempts.iter().map(|a| (&a.r, a.state)).collect::<Vec<_>>(),
                vec![(&r, AttemptState::Running)]
            );
            assert!(
                sh_status(b, r1, &format!("test -x {root}/bin/old/sleipnir")).0,
                "the old bundle went while its job ran"
            );
            release(b, r1, prefix, "u1");
            new.send(&Frame::Attach {
                r: r.clone(),
                log_offset: 0,
            });
            assert_eq!(verdict(&new.finished(&r)), "Pass");
            new.next("state after the cleanup", |f| {
                matches!(f, Frame::State { .. }).then_some(())
            });
            assert!(
                !sh_status(b, r1, &format!("test -e {root}/bin/old")).0,
                "the old bundle stayed with nothing running from it"
            );
            new.send(&Frame::Done { r });
            new.bye();
        })
        .unwrap();
    }

    /// [C] The log comes from the attempt's file by offset: the channel is cut after the first part, the job writes the
    /// rest with no link, and a new channel attached at an earlier offset sends exactly the bytes from there to the end,
    /// so the stream equals the file.
    #[test]
    #[ignore = "fleet"]
    fn logs_come_from_the_file_by_offset() {
        saman::entry(|b2| {
            let (r1, prefix) = ("r1", "fslg");
            let root = root(b2, r1, "fs-log", &[BUNDLE]);
            let img = image(b2, r1);
            let mut a = Link::open(b2, r1, &root, BUNDLE, "hublg", prefix);
            a.hello();
            let r = jr("l1", 7);
            a.run(
                &r,
                &img,
                "seq 1 30000; mkfifo /tmp/gate; read x < /tmp/gate; seq 30001 60000",
            );
            a.log_until("l1", "\n30000\n");
            let first = a.log("l1");
            drop(a);
            release(b2, r1, prefix, "l1");
            skuld::wait_until("l1's result.json", WAIT, || {
                sh_status(b2, r1, &format!("test -e {root}/jobs/l1.1/result.json"))
                    .0
                    .then_some(())
            });
            let keep = first.len() as u64 - 100;
            let mut b = Link::open(b2, r1, &root, BUNDLE, "hublg", prefix);
            let (_, attempts, _) = b.hello();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].state, AttemptState::Finished);
            b.send(&Frame::Attach {
                r: r.clone(),
                log_offset: keep,
            });
            assert_eq!(verdict(&b.finished(&r)), "Pass");
            let rest = b.logs.get("l1").cloned().unwrap_or_default();
            assert_eq!(
                rest.first().map(|(o, _)| *o),
                Some(keep),
                "the stream starts at the hub's offset"
            );
            let mut stream = first[..keep as usize].to_vec();
            for (offset, bytes) in &rest {
                assert_eq!(
                    *offset,
                    stream.len() as u64,
                    "a gap or an overlap in the stream"
                );
                stream.extend_from_slice(bytes);
            }
            let file = sh_status(b2, r1, &format!("cat {root}/jobs/l1.1/log")).1;
            assert_eq!(stream.len(), file.len());
            assert!(stream == file, "the stream differs from the file");
            assert!(String::from_utf8_lossy(&file).contains("\n60000\n"));
            b.send(&Frame::Done { r });
            b.bye();
        })
        .unwrap();
    }

    /// [C] Linger is read again at every `hello`: runner 2 starts without it and says so twice; once linger is turned on
    /// there, the next `hello` says it is on.
    #[test]
    #[ignore = "fleet"]
    fn no_linger_is_reported_at_every_hello() {
        saman::entry(|b| {
            let r2 = "r2";
            let root = root(b, r2, "fs-linger", &[BUNDLE]);
            let mut a = Link::open(b, r2, &root, BUNDLE, "hubln", "fsln");
            assert!(!a.hello().0, "linger reported on a runner without it");
            assert!(!a.hello().0, "linger reported on the second hello");
            let share = stig::var("DRGNX_FLEET_SHARE").unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&PathBuf::from(share).join("enable-linger")),
                b"",
            )
            .unwrap();
            skuld::wait_until("linger on runner 2", WAIT, || {
                (sh(
                    b,
                    r2,
                    "loginctl show-user $(id -u) --property=Linger --value",
                ) == "yes")
                    .then_some(())
            });
            assert!(a.hello().0, "linger turned on, not reported");
            a.bye();
        })
        .unwrap();
    }
}
