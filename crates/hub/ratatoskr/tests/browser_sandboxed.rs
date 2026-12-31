//! The agent browser under a real sandbox: a session spec with `browser`, prepared by Gleipnir and spawned through
//! draugr, so the inner helper forks `ratatoskr browser-host` under the browser layer, with the stand-in Chromium
//! (`tests/data/fake-chromium.sh`) as its program. The sandbox lane's (`#[ignore]`): bwrap, user namespaces and
//! Landlock ABI 9, which no container has. Fixtures live under /tmp/glp-XXXXXX; HOME points there.
#![cfg(target_os = "linux")]

use gleipnir::{BROWSER_DIR_FULL, Net, RelayPort, Sandbox, SpecBrowser, Tier};
use heimdall::codec::{Frame, FrameDecoder, KIND_CDP, KIND_CONTROL};
use holl::agents::launch::{NetCell, scratch_dir};
use holl::agents::lock::{Enforced, LaunchPlan};
use holl::sandbox::{self, SessionShape, helper_at};
use runstav::paths::Env;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

const RATATOSKR: &str = env!("CARGO_BIN_EXE_drgnx");

fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

/// The hub's side of the socketpair: frames out, frames in (the others kept for later).
struct Hub {
    s: UnixStream,
    dec: FrameDecoder,
    backlog: Vec<Frame>,
}

impl Hub {
    fn send(&mut self, kind: u8, payload: &str) {
        self.s
            .write_all(&Frame::encode(kind, payload.as_bytes()))
            .unwrap();
    }

    fn wait(&mut self, what: &str, within: Duration, want: impl Fn(&Frame) -> bool) -> Frame {
        // a short read timeout, so each look returns; skuld's wait bounds the whole
        self.s
            .set_read_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let mut buf = [0u8; 65536];
        skuld::wait_until(what, within.as_secs().max(1), || {
            if let Some(i) = self.backlog.iter().position(&want) {
                return Some(self.backlog.remove(i));
            }
            match self.s.read(&mut buf) {
                Ok(0) => panic!("the host closed before {what}; got {:?}", self.backlog),
                Ok(n) => self.backlog.extend(self.dec.push(&buf[..n]).unwrap()),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => panic!("{e}"),
            }
            None
        })
    }

    fn event(&mut self, ev: &str) -> Value {
        let f = self.wait(ev, Duration::from_secs(10), |f| {
            f.kind == KIND_CONTROL
                && serde_json::from_slice::<Value>(&f.payload).is_ok_and(|v| v["ev"] == ev)
        });
        serde_json::from_slice(&f.payload).unwrap()
    }
}

/// The browser host starts under its layer: its own check passes there (it refuses to run otherwise), Chromium
/// starts with its pipe, a CDP message gets its reply, its stderr comes out as an event, and a stop ends it.
#[test]
#[ignore = "the sandbox lane: bwrap, user namespaces and Landlock ABI 9"]
fn the_host_starts_under_its_layer() {
    saman::entry(|b2| {
        let abi = gleipnir::landlock::kernel_abi();
        assert!(
            abi >= 9,
            "the kernel's Landlock ABI is {abi}: the browser needs 9"
        );
        let dir = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        for d in ["home", "wt", "run", "t"] {
            eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
        }
        let s = |rel: &str| b.join(rel).to_str().unwrap().to_owned();
        let env = Env::new(
            &[
                (stig::HOME_VAR, &s("home")),
                (stig::SYSTEM_RUNTIME_VAR, &s("run")),
                ("TMPDIR", &s("t")),
                ("PATH", "/usr/bin:/bin"),
            ],
            rustix::process::geteuid().as_raw(),
        );
        let plan = LaunchPlan {
            argv: vec!["/bin/bash".into(), "-c".into(), "sleep 60".into()],
            env: vec![],
            session_meta: None,
            protected_ro: vec![],
            login_dir: None,
            enforced: Enforced::Yes,
            gateway: false,
            trace: None,
            ro_files: Vec::new(),
            gateway_url_env: Vec::new(),
            secrets_bus: false,
            starts_apart: false,
            own_home: None,
        };
        let data = data_dir();
        let shape = SessionShape {
            sid: "S1".into(),
            cwd: b.join("wt"),
            write: vec![b.join("wt")],
            read: vec![data.clone()],
            net: NetCell::ProviderOnly,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        };
        let sb = Sandbox::detect(b2, Tier::Full, helper_at(Path::new(RATATOSKR)), None)
            .unwrap_or_else(|r| panic!("the full tier is not usable here: {r}"));
        let target = sb.target().unwrap();
        let ctx = sandbox::context(b2, &env);
        let scratch = scratch_dir(b2, &env, "S1").unwrap();
        let built = saman::entry(|t| {
            let on = sandbox::On {
                b: t,
                tier: sb.tier(),
                target,
            };
            sandbox::session_spec(b2, on, &env, &ctx, &plan, &shape, &scratch)
        })
        .unwrap()
        .unwrap_or_else(|r| panic!("refused: {r}"));
        let mut spec = built.spec;
        if let Net::Isolated { relay, .. } = &mut spec.net {
            let socket = relay[0].socket.with_file_name("web.sock");
            relay.push(RelayPort { port: 3130, socket });
        }
        spec.browser = Some(SpecBrowser {
            program: data.join("fake-chromium.sh"),
            own_dir: BROWSER_DIR_FULL.into(),
            web_port: 3130,
            local_ports: vec![],
            extra_read: vec![data],
            host_args: vec!["--full".into(), "--max-message".into(), "1048576".into()],
        });
        let valid =
            gleipnir::validate(b2, spec, &ctx, target).unwrap_or_else(|r| panic!("refused: {r}"));
        let (hub, end) = UnixStream::pair().unwrap();
        let command = vec![
            built.program.to_string_lossy().into_owned(),
            "-c".into(),
            "sleep 60".into(),
        ];
        let prepared = sb
            .prepare(b2, valid, command, Some(end.into()))
            .unwrap_or_else(|r| panic!("refused: {r}"));
        saman::block_on_current(async {
            let mut child = draugr::spawn_pinned(sandbox::to_draugr(prepared.invocation))
                .await
                .expect("spawn");
            let status = prepared.status.expect("a status pipe");
            let layers = gleipnir::inner::read_status_for(
                status,
                &|d| child.stderr().ended(d),
                Duration::from_secs(20),
                prepared.browser,
            )
            .unwrap_or_else(|r| panic!("the sandbox did not start: {r}\n{}", child.stderr_tail()));
            assert!(layers.browser, "{layers:?}");
            let talk = saman::spawn_blocking("browser_sandboxed", move |_b| {
                let mut hub = Hub {
                    s: hub,
                    dec: FrameDecoder::new((1 << 20) + 64),
                    backlog: vec![],
                };
                hub.send(KIND_CONTROL, &json!({"op": "start"}).to_string());
                let started = hub.event("started");
                assert!(started["pid"].as_i64().is_some_and(|p| p > 0), "{started}");
                hub.send(KIND_CDP, r#"{"id":1,"method":"Browser.getVersion"}"#);
                let reply = hub.wait("the reply", Duration::from_secs(10), |f| f.kind == KIND_CDP);
                let reply: Value = serde_json::from_slice(&reply.payload).unwrap();
                assert_eq!(reply["id"], 1, "{reply}");
                assert_eq!(hub.event("stderr")["line"], "fake-chromium: up");
                hub.send(
                    KIND_CONTROL,
                    &json!({"op": "stop", "why": "idle"}).to_string(),
                );
                hub.event("exited")
            });
            let exited = talk.await;
            // SAFETY: the sandbox's own process group, which draugr made.
            unsafe { libc::kill(-child.id(), libc::SIGKILL) };
            annall::done(child.wait().await, "browser_sandboxed");
            let exited = exited.unwrap_or_else(|e| panic!("{e}\n{}", child.stderr_tail()));
            assert!(
                exited["code"].is_number() || exited["signal"].is_number(),
                "{exited}"
            );
        });
    })
    .unwrap();
}

/// A worker session's launch with the browser, as the hub makes it (`launch_on` with a `BrowserShape`: the relays,
/// the socketpair, `Spec.browser`), the stand-in Chromium as its program; the agent runs `bash -c AGENT` in `wt`.
/// With PROBE, `gleipnir-probe` (built next to ratatoskr) is copied to `bin/` beside `wt`, which the agent reads, so it
/// can serve a dev server as `../bin/gleipnir-probe serve-http …`.
struct Launched {
    _dir: tempfile::TempDir,
    b: PathBuf,
    launch: holl::agents::launch::Launch,
}

fn launch_with_browser(b: &saman::Blocking, agent: &str) -> Launched {
    launch_with(b, agent, false)
}

fn launch_with(b2: &saman::Blocking, agent: &str, probe: bool) -> Launched {
    let abi = gleipnir::landlock::kernel_abi();
    assert!(
        abi >= 9,
        "the kernel's Landlock ABI is {abi}: the browser needs 9"
    );
    let dir = tempfile::Builder::new()
        .prefix("glp-")
        .tempdir_in("/tmp")
        .unwrap();
    let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
    for d in ["home", "wt", "run", "t"] {
        eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
    }
    let s = |rel: &str| b.join(rel).to_str().unwrap().to_owned();
    let env = Env::new(
        &[
            (stig::HOME_VAR, &s("home")),
            (stig::SYSTEM_RUNTIME_VAR, &s("run")),
            ("TMPDIR", &s("t")),
            ("PATH", "/usr/bin:/bin"),
        ],
        rustix::process::geteuid().as_raw(),
    );
    let plan = LaunchPlan {
        argv: vec!["/bin/bash".into(), "-c".into(), agent.into()],
        env: vec![],
        session_meta: None,
        protected_ro: vec![],
        login_dir: None,
        enforced: Enforced::Yes,
        gateway: false,
        trace: None,
        ro_files: Vec::new(),
        gateway_url_env: Vec::new(),
        secrets_bus: false,
        starts_apart: false,
        own_home: None,
    };
    let data = data_dir();
    let mut read = vec![data.clone()];
    if probe {
        let built = Path::new(RATATOSKR).with_file_name("gleipnir-probe");
        assert!(
            eitri::fs::present(b2, &built),
            "build gleipnir-probe first: {}",
            built.display()
        );
        eitri::fs::create_dir_all(b2, b.join("bin")).unwrap();
        hlaup::copy(b2, &built, &b.join("bin/gleipnir-probe")).unwrap();
        read.push(b.join("bin"));
    }
    let shape = SessionShape {
        sid: "S1".into(),
        cwd: b.join("wt"),
        write: vec![b.join("wt")],
        read,
        net: NetCell::ProviderOnly,
        sockets: vec![],
        browser: Some(sandbox::BrowserShape {
            program: data.join("fake-chromium.sh"),
            kind: holl::browser::resolve::Kind::Full,
            web_port: sandbox::WEB_PORT,
            cdp_port: sandbox::CDP_PORT,
            local_ports: vec![3000],
            max_message: 1 << 20,
            secret: holl::browser::Secret::new(b2).unwrap(),
        }),
        resume: None,
        view: None,
    };
    let sb = Sandbox::detect(b2, Tier::Full, helper_at(Path::new(RATATOSKR)), None)
        .unwrap_or_else(|r| panic!("the full tier is not usable here: {r}"));
    let launch = holl::agents::launch::launch_on(b2, &env, &sb, &plan, &shape)
        .unwrap_or_else(|r| panic!("refused: {r}"));
    assert!(launch.browser.is_some(), "the hub's end of the socketpair");
    Launched {
        _dir: dir,
        b,
        launch,
    }
}

/// The processes under PID (its descendants, PID included) whose command line names the stand-in Chromium.
fn chromiums_under(b: &saman::Blocking, pid: i32) -> Vec<i32> {
    procs_under(b, pid, "fake-chromium")
}

/// The processes under PID (PID included) whose command line holds NAME ("" for every one), zombies left out.
fn procs_under(b: &saman::Blocking, pid: i32, name: &str) -> Vec<i32> {
    let mut parent = std::collections::HashMap::new();
    let mut named = Vec::new();
    for e in eitri::fs::read_dir(b, "/proc").unwrap().flatten() {
        let Some(p) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else {
            continue;
        };
        let Ok(stat) = eitri::fs::read_to_string(b, format!("/proc/{p}/stat")) else {
            continue;
        };
        // the field after the command's closing parenthesis: state, then the parent's pid
        let ppid = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|x| x.parse::<i32>().ok())
            .unwrap_or(0);
        parent.insert(p, ppid);
        let zombie = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            == Some("Z");
        if !zombie
            && eitri::fs::read(b, format!("/proc/{p}/cmdline"))
                .is_ok_and(|c| String::from_utf8_lossy(&c).contains(name))
        {
            named.push(p);
        }
    }
    named
        .into_iter()
        .filter(|&p| {
            let mut cur = p;
            for _ in 0..64 {
                if cur == pid {
                    return true;
                }
                match parent.get(&cur) {
                    Some(&pp) if pp > 0 => cur = pp,
                    _ => return false,
                }
            }
            false
        })
        .collect()
}

/// Until F holds, within WITHIN (a failure guard: it ends as soon as F holds).
fn until(what: &str, within: Duration, f: impl Fn() -> bool) {
    skuld::wait_until(what, within.as_secs().max(1), || f().then_some(()));
}

/// Review Focus 1: the hub ends while the session's browser runs. Its end of the socketpair goes with it; the browser
/// host sees EOF, stops Chromium and exits, so no Chromium is left; the agent itself runs on.
#[test]
#[ignore = "the sandbox lane: bwrap, user namespaces and Landlock ABI 9"]
fn a_hub_restart_leaves_no_chromium() {
    saman::entry(|b| {
        let mut l = launch_with_browser(b, "sleep 60");
        let hub_end = l.launch.browser.take().unwrap();
        let status = l.launch.status.take().expect("a status pipe");
        let spec = std::mem::replace(
            &mut l.launch.spec,
            draugr::Spec {
                program: PathBuf::new(),
                args: vec![],
                env: vec![],
                cwd: None,
                stdin_null: true,
                pass_fds: vec![],
                new_session: false,
            },
        );
        saman::entry(|b| {
            saman::block_on_current(async {
                let mut child = draugr::spawn_pinned(spec).await.expect("spawn");
                gleipnir::inner::read_status_for(
                    status,
                    &|d| child.stderr().ended(d),
                    Duration::from_secs(20),
                    true,
                )
                .unwrap_or_else(|r| {
                    panic!("the sandbox did not start: {r}\n{}", child.stderr_tail())
                });
                let pid = child.id();
                let mut hub = Hub {
                    s: hub_end,
                    dec: FrameDecoder::new((1 << 20) + 64),
                    backlog: vec![],
                };
                hub.send(KIND_CONTROL, &json!({"op": "start"}).to_string());
                let started = hub.event("started");
                assert!(started["pid"].as_i64().is_some_and(|p| p > 0), "{started}");
                assert!(!chromiums_under(b, pid).is_empty(), "the stand-in runs");
                // the hub goes: its end of the socketpair closes with it
                drop(hub);
                until("no Chromium left", Duration::from_secs(15), || {
                    chromiums_under(b, pid).is_empty()
                });
                // the agent is not the browser's: it runs on until its session ends
                assert!(
                    eitri::fs::metadata_async(format!("/proc/{pid}"))
                        .await
                        .is_ok(),
                    "the sandbox ended with the browser"
                );
                // SAFETY: the sandbox's own process group, which draugr made.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                annall::done(child.wait().await, "browser_sandboxed");
            })
        })
        .unwrap();
        drop(l);
    })
    .unwrap();
}

/// No CDP port listens inside the session but the relay's 9222: with the browser started, the netns's TCP listeners
/// are the three relays' (3128 provider, 9222 CDP, 3130 web) and nothing else.
#[test]
#[ignore = "the sandbox lane: bwrap, user namespaces and Landlock ABI 9"]
fn there_is_no_listening_cdp_port_inside() {
    saman::entry(|b| {
    let mut l = launch_with_browser(b,
        "while [ ! -e go ]; do sleep 0.05; done; cat /proc/net/tcp /proc/net/tcp6 > tcp.tmp; mv tcp.tmp tcp; sleep 60",
    );
    let wt = l.b.join("wt");
    let hub_end = l.launch.browser.take().unwrap();
    let status = l.launch.status.take().expect("a status pipe");
    let spec = std::mem::replace(
        &mut l.launch.spec,
        draugr::Spec {
            program: PathBuf::new(),
            args: vec![],
            env: vec![],
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        },
    );
    saman::block_on_current(async {
        let mut child = draugr::spawn_pinned(spec).await.expect("spawn");
        gleipnir::inner::read_status_for(
            status,
            &|d| child.stderr().ended(d),
            Duration::from_secs(20),
            true,
        )
        .unwrap_or_else(|r| panic!("the sandbox did not start: {r}\n{}", child.stderr_tail()));
        let mut hub = Hub {
            s: hub_end,
            dec: FrameDecoder::new((1 << 20) + 64),
            backlog: vec![],
        };
        hub.send(KIND_CONTROL, &json!({"op": "start"}).to_string());
        hub.event("started");
        eitri::fs::write_async(wt.join("go"), "").await.unwrap();
        until(
            "the agent's look at its listeners",
            Duration::from_secs(10),
            || eitri::fs::present(b, wt.join("tcp")),
        );
        let text = eitri::fs::read_to_string_async(wt.join("tcp")).await.unwrap();
        let mut listening: Vec<u16> = text
            .lines()
            .filter_map(|line| {
                let f: Vec<&str> = line.split_whitespace().collect();
                // sl local_address rem_address st …: state 0A is LISTEN
                (f.len() > 3 && f[3] == "0A")
                    .then(|| f[1].rsplit_once(':'))
                    .flatten()
                    .and_then(|(_, port)| u16::from_str_radix(port, 16).ok())
            })
            .collect();
        listening.sort_unstable();
        listening.dedup();
        assert_eq!(listening, [3128, 3130, 9222], "{text}");
        // SAFETY: the sandbox's own process group, which draugr made.
        unsafe { libc::kill(-child.id(), libc::SIGKILL) };
        annall::done(child.wait().await, "browser_sandboxed");
    });
}).unwrap();
}

/// The doctor's check, for real: a hub in a fixture environment runs `browser/check` with the stand-in that returns a
/// fixed PNG as the browser. The throwaway session starts under the real sandbox, the hub connects to its own broker,
/// opens the page and takes the screenshot; the result is kept in `<state>/hub/browser-check.json`.
#[test]
#[ignore = "the sandbox lane: bwrap, user namespaces and Landlock ABI 9"]
fn the_check_takes_a_screenshot() {
    saman::entry(|b2| {
        use holl::client::Client;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        for d in ["home", "run", "t"] {
            eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
        }
        eitri::fs::set_permissions(b2, b.join("run"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        let env = Env::new(
            &[
                (stig::HOME_VAR, b.join("home").to_str().unwrap()),
                (stig::SYSTEM_RUNTIME_VAR, b.join("run").to_str().unwrap()),
                ("TMPDIR", b.join("t").to_str().unwrap()),
                ("PATH", "/usr/bin:/bin"),
            ],
            rustix::process::geteuid().as_raw(),
        );
        let me = std::process::id();
        let mut hub = holl::proc::Command::new(RATATOSKR)
            .args(["serve", "--foreground", "--parent-pid", &me.to_string()])
            .env_clear()
            .envs([
                (stig::HOME_VAR, b.join("home")),
                (stig::SYSTEM_RUNTIME_VAR, b.join("run")),
                ("TMPDIR", b.join("t")),
                ("PATH", PathBuf::from("/usr/bin:/bin")),
                ("RATATOSKR_SUPERVISOR", PathBuf::from("none")),
            ])
            .current_dir(&b)
            .spawn(
                b2,
                holl::proc::Io::Null,
                holl::proc::Io::Null,
                holl::proc::Io::file(
                    eitri::create_exclusive(b2, &b.join("hub.err"), 0o666).unwrap(),
                ),
            )
            .expect("the hub");
        // the hub's stderr says why when it never answers
        let mut c = skuld::wait_until(
            &format!("the hub: {}", b.join("hub.err").display()),
            30,
            || Client::user(b2, &env, Duration::from_secs(2)).ok(),
        );
        let program = data_dir().join("fake-chromium-png.sh");
        let held = c
            .call(
                "config/settings",
                json!({"overrides": [{"name": "agents.browser-program", "source": "row",
                                  "value": program.to_str().unwrap()}]}),
                Duration::from_secs(10),
            )
            .expect("the browser program setting");
        // the program an agent's browser is comes from the user alone: the value waits for their yes
        let confirmed = c
            .call(
                "config/settings-confirm",
                json!({"id": held["pending"][0]["id"], "allow": true}),
                Duration::from_secs(10),
            )
            .expect("the user's yes");
        assert_eq!(confirmed["applied"], true, "{held} {confirmed}");
        let r = c.call("browser/check", json!({}), Duration::from_secs(60));
        let kept = eitri::fs::read_to_string(
            b2,
            runstav::paths::state_dir(&env).join("hub/browser-check.json"),
        );
        drop(c);
        annall::done(hub.kill(), "browser_sandboxed");
        annall::done(hub.wait(), "browser_sandboxed");
        let r = r.unwrap_or_else(|e| {
            panic!(
                "browser/check: {e}: {}",
                eitri::fs::read_to_string(b2, b.join("hub.err")).unwrap_or_default()
            )
        });
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["screenshot_bytes"], 70, "{r}");
        assert_eq!(r["sys_missed"], false, "{r}");
        assert!(r["start_ms"].as_u64().is_some_and(|ms| ms > 0), "{r}");
        assert_eq!(
            serde_json::from_str::<Value>(&kept.expect("the result is kept")).unwrap(),
            r
        );
    })
    .unwrap();
}

/// L's launch spawned, its status read (it must say the browser host is ready), the host's end in a `Hub` and the
/// browser started.
async fn spawn_and_start(l: &mut Launched) -> (draugr::Child, Hub) {
    let hub_end = l.launch.browser.take().unwrap();
    let status = l.launch.status.take().expect("a status pipe");
    let spec = std::mem::replace(
        &mut l.launch.spec,
        draugr::Spec {
            program: PathBuf::new(),
            args: vec![],
            env: vec![],
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        },
    );
    let child = draugr::spawn_pinned(spec).await.expect("spawn");
    gleipnir::inner::read_status_for(
        status,
        &|d| child.stderr().ended(d),
        Duration::from_secs(20),
        true,
    )
    .unwrap_or_else(|r| panic!("the sandbox did not start: {r}\n{}", child.stderr_tail()));
    let mut hub = Hub {
        s: hub_end,
        dec: FrameDecoder::new((1 << 20) + 64),
        backlog: vec![],
    };
    hub.send(KIND_CONTROL, &json!({"op": "start"}).to_string());
    let started = hub.event("started");
    assert!(started["pid"].as_i64().is_some_and(|p| p > 0), "{started}");
    (child, hub)
}

/// The agent's dev server on a local port (3000), started inside the sandbox (`gleipnir-probe serve-http`), is what
/// the agent's browser reaches: `Page.navigate` to `http://127.0.0.1:3000/` goes straight to it on the session's own
/// loopback, through the browser layer's local ports, and the page's body comes back over CDP.
#[test]
#[ignore = "the sandbox lane: bwrap, user namespaces, Landlock ABI 9 and gleipnir-probe next to drgnx"]
fn a_browser_session_starts_and_reaches_its_dev_server() {
    saman::entry(|b2| {
    let mut l = launch_with(b2,
        "../bin/gleipnir-probe serve-http 3000 1 dev-ok > served.tmp; mv served.tmp served; sleep 60",
        true,
    );
    let wt = l.b.join("wt");
    saman::block_on_current(async {
        let (mut child, mut hub) = spawn_and_start(&mut l).await;
        let nav = saman::spawn_blocking("browser_sandboxed", move |_b| {
            hub.send(
                KIND_CDP,
                r#"{"id":7,"method":"Page.navigate","params":{"url":"http://127.0.0.1:3000/app"}}"#,
            );
            let reply = hub.wait("the navigation", Duration::from_secs(20), |f| {
                f.kind == KIND_CDP
                    && serde_json::from_slice::<Value>(&f.payload).is_ok_and(|v| v["id"] == 7)
            });
            serde_json::from_slice::<Value>(&reply.payload).unwrap()
        })
        .await;
        let reply = nav.unwrap_or_else(|e| panic!("{e}\n{}", child.stderr_tail()));
        assert_eq!(reply["result"]["status"], 200, "{reply}");
        assert_eq!(reply["result"]["body"], "dev-ok", "{reply}");
        // the dev server says it served that one request
        until("the dev server's report", Duration::from_secs(10), || {
            eitri::fs::present(b2, wt.join("served"))
        });
        let served = eitri::fs::read_to_string_async(wt.join("served")).await.unwrap();
        assert!(
            served.contains("\"result\":\"reached\"") && served.contains("served 1"),
            "{served}"
        );
        // SAFETY: the sandbox's own process group, which draugr made.
        unsafe { libc::kill(-child.id(), libc::SIGKILL) };
        annall::done(child.wait().await, "browser_sandboxed");
    });
}).unwrap();
}

/// The session ends (its agent exits) while its browser runs: nothing of it is left. No process of the sandbox runs
/// (the agent, its relays, the browser host, Chromium), no stand-in Chromium runs anywhere, and the hub's end of the
/// socketpair reads EOF. (The session dir and the scratch dir are the hub's: a session can be resumed, so they stay
/// until it is closed.)
#[test]
#[ignore = "the sandbox lane: bwrap, user namespaces and Landlock ABI 9"]
fn everything_is_gone_after_the_session() {
    saman::entry(|b2| {
        let mut l = launch_with_browser(b2, "while [ ! -e go ]; do sleep 0.05; done; exit 0");
        let wt = l.b.join("wt");
        saman::entry(|b| {
            saman::block_on_current(async {
                let (mut child, hub) = spawn_and_start(&mut l).await;
                let pid = child.id();
                assert!(!chromiums_under(b, pid).is_empty(), "the stand-in runs");
                let ran = procs_under(b, pid, "");
                assert!(
                    ran.len() >= 3,
                    "the sandbox, the browser host, Chromium: {ran:?}"
                );
                // the agent ends: so does its session
                eitri::fs::write_async(wt.join("go"), "").await.unwrap();
                let status = stund::real::timeout(Duration::from_secs(20), child.wait())
                    .await
                    .unwrap_or_else(|_| {
                        panic!("the agent's exit ended no sandbox\n{}", child.stderr_tail())
                    });
                assert!(status.is_ok(), "{status:?}");
                until(
                    "no process of the session left",
                    Duration::from_secs(10),
                    || {
                        ran.iter().all(|p| {
                            match eitri::fs::read_to_string(b, format!("/proc/{p}/stat")) {
                                Err(_) => true,
                                Ok(s) => {
                                    s.rsplit_once(')')
                                        .and_then(|(_, rest)| rest.split_whitespace().next())
                                        == Some("Z")
                                }
                            }
                        })
                    },
                );
                assert!(
                    chromiums_under(b, 1).is_empty(),
                    "a stand-in Chromium is left"
                );
                let mut s = hub.s;
                s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut b = [0u8; 4096];
                loop {
                    match s.read(&mut b) {
                        Ok(0) => break,
                        Ok(_) => continue,
                        Err(e) => panic!("the hub's end did not read EOF: {e}"),
                    }
                }
            })
        })
        .unwrap();
    })
    .unwrap();
}
