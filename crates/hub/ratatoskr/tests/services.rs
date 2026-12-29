//! The services the hub runs as processes, against the real binary: the test probe stands in the index's place
//! (`DRGNX_TEST_PROBE`), is killed, and is started again. The row needs the test hooks.
#![cfg(feature = "test-hooks")]

use crate::support::{Client, Hub, Root};
use runstav::paths::{self, Env};
#[cfg(target_os = "linux")]
use runstav::service::{HELLO, Service};
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use std::time::Duration;

/// The entry of the service NAME in `services/list`; null when the hub keeps none.
fn entry(c: &mut Client, id: u64, name: &str) -> Value {
    c.send(json!({"id": id, "method": "services/list"}));
    let (answer, _) = c.answer(id);
    let all = answer["result"]["services"].as_array().cloned();
    let mut named = all.unwrap_or_default().into_iter();
    named.find(|s| s["service"] == name).unwrap_or_default()
}

/// The probe's entry.
fn service(c: &mut Client, id: u64) -> Value {
    entry(c, id, "index")
}

/// The service once it is running as another process than NOT.
fn running(c: &mut Client, ids: &mut u64, not: u64) -> Value {
    skuld::wait_until("the probe runs", 30, || {
        *ids += 1;
        let s = service(c, *ids);
        (s["state"] == "running" && s["pid"] != not).then_some(s)
    })
}

fn probe(c: &mut Client, id: u64, method: &str) {
    c.send(json!({"id": id, "method": "__test_probe",
        "params": {"service": "index", "method": method, "params": {"n": id}}}));
}

#[test]
fn a_killed_service_fails_its_call_and_is_started_again() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        root.extra.push(("DRGNX_TEST_PROBE".into(), "index".into()));
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 2);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        let mut ids = 100;
        let first = running(&mut c, &mut ids, 0);
        assert_eq!(first["service"], "index", "{first}");
        probe(&mut c, 1, "probe/echo");
        let (answer, _) = c.answer(1);
        assert_eq!(answer["result"]["echo"], json!({"n": 1}), "{answer}");
        assert_eq!(answer["result"]["pid"], first["pid"], "{answer}");

        probe(&mut c, 2, "probe/hold");
        // the call is in the process before it is killed: one that was not sent would say `sent: false`
        probe(&mut c, 3, "probe/echo");
        let (answer, _) = c.answer(3);
        assert!(answer["result"].is_object(), "{answer}");
        let pid = i32::try_from(first["pid"].as_u64().expect("a pid")).expect("a pid");
        // SAFETY: a signal to the process the hub named as its service; no memory is touched
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        let (answer, _) = c.answer(2);
        assert_eq!(answer["error"]["code"], "unavailable", "{answer}");
        assert_eq!(answer["error"]["data"]["sent"], true, "{answer}");

        let second = running(&mut c, &mut ids, u64::from(pid.unsigned_abs()));
        probe(&mut c, 4, "probe/echo");
        let (answer, _) = c.answer(4);
        assert_eq!(answer["result"]["pid"], second["pid"], "{answer}");
        hub.end(b);
    })
    .unwrap();
}

/// The hub with the probe in the index's place, a client that said hello, and the running probe.
fn with_probe(
    b: &saman::Blocking,
    settings: Option<&str>,
    check: impl FnOnce(&Root, &std::path::Path, &mut Client, &mut u64, Value),
) {
    with_probe_env(b, &[], settings, check);
}

/// [`with_probe`], with the variables EXTRA in the hub's environment.
fn with_probe_env(
    b: &saman::Blocking,
    extra: &[(&str, &str)],
    settings: Option<&str>,
    check: impl FnOnce(&Root, &std::path::Path, &mut Client, &mut u64, Value),
) {
    let mut root = Root::new(b);
    root.extra.push(("DRGNX_TEST_PROBE".into(), "index".into()));
    root.extra
        .extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    if let Some(settings) = settings {
        use std::os::unix::fs::PermissionsExt;
        let config = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &config).unwrap();
        let file = config.join("settings.toml");
        eitri::fs::write(b, &file, settings).unwrap();
        eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let socket = root.socket(b);
    let mut hub = Hub::start(b, &root, 2);
    hub.wait_ready(b, &socket);
    let mut c = Client::open(b, &socket);
    c.hello(b, &socket);
    let mut ids = 100;
    let first = running(&mut c, &mut ids, 0);
    check(&root, &socket, &mut c, &mut ids, first);
    hub.end(b);
}

#[test]
fn a_call_that_only_reads_ends_in_its_service_when_its_client_goes() {
    saman::entry(|b| {
        with_probe(b, None, |_, socket, c, ids, _| {
            let mut gone = Client::open(b, socket);
            gone.hello(b, socket);
            probe(&mut gone, 2, "runners/list");
            // the call before this one is in the process when this one is answered
            probe(&mut gone, 3, "probe/echo");
            let (answer, _) = gone.answer(3);
            assert!(answer["result"].is_object(), "{answer}");
            drop(gone);
            skuld::wait_until("the held call is given up", 30, || {
                *ids += 1;
                probe(c, *ids, "probe/dropped");
                let (answer, _) = c.answer(*ids);
                (answer["result"] == 1).then_some(())
            });
        });
    })
    .unwrap();
}

#[test]
fn a_service_has_a_control_socket_and_logs_its_stop() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    saman::entry(|b| {
        with_probe(b, None, |root, socket, c, ids, first| {
            // its own watchdog and forced end answer beside the hub's
            let ctl = paths::ctl_path(&socket.with_extension("index.sock"));
            let ask = |method: &str| -> Value {
                let line = saman::block_on_current(async {
                    let mut stream = tokio::net::UnixStream::connect(&ctl)
                        .await
                        .unwrap_or_else(|e| panic!("{}: {e}", ctl.display()));
                    let asked = format!("{{\"id\":1,\"method\":\"{method}\"}}\n");
                    stream.write_all(asked.as_bytes()).await.expect("asked");
                    let mut line = String::new();
                    stund::real::timeout(
                        std::time::Duration::from_secs(10),
                        BufReader::new(stream).read_line(&mut line),
                    )
                    .await
                    .expect("in time")
                    .expect("answered");
                    line
                });
                serde_json::from_str(&line).expect("json")
            };
            let answer = ask("status");
            assert!(answer["result"].is_object(), "{answer}");
            // it writes a dump of itself, in its own folder
            let answer = ask("stacks");
            let dump = answer["result"]["path"].as_str().unwrap_or_default();
            assert!(dump.contains("/service/index/"), "{answer}");
            skuld::wait_until("the dump is written", 15, || {
                eitri::fs::read_to_string(b, dump)
                    .ok()
                    .filter(|text| text.contains("ratatoskr stacks dump"))
            });

            let pid = i32::try_from(first["pid"].as_u64().expect("a pid")).expect("a pid");
            // SAFETY: a signal to the process the hub named as its service; no memory is touched
            assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
            let second = running(c, ids, u64::from(pid.unsigned_abs()));
            assert!(second["pid"] != first["pid"], "{second}");
            let vars = root.vars();
            let pairs: Vec<(&str, &str)> =
                vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let env = Env::new(&pairs, unsafe { libc::geteuid() });
            let log = paths::state_dir(&env).join("hub/service/index");
            skuld::wait_until("the stop is in the service's log", 30, || {
                let entries = eitri::fs::read_dir(b, &log).ok()?;
                entries
                    .filter_map(Result::ok)
                    .filter_map(|e| eitri::fs::read_to_string(b, e.path()).ok())
                    .any(|text| text.contains("SIGTERM"))
                    .then_some(())
            });
        });
    })
    .unwrap();
}

// the bytes the hub sends a service hold the settings it declares, and nothing of the others
#[test]
fn a_service_is_sent_only_the_settings_it_declares() {
    let settings = "search.base = \"base-of-the-probe\"\n\
        [ai.providers.mine]\nname = \"Mine\"\nkind = \"openai\"\n\
        url = \"https://someone:hunter2@example.invalid/v1\"\nkey_env = \"sk-pasted-0123456789\"\n";
    saman::entry(|b| {
        with_probe(b, Some(settings), |_, _, c, ids, _| {
            skuld::wait_until("the settings file reaches the probe", 30, || {
                *ids += 1;
                probe(c, *ids, "probe/settings");
                let (answer, _) = c.answer(*ids);
                let sent = answer["result"].as_str()?.to_string();
                sent.contains("base-of-the-probe").then(|| {
                    assert!(
                        !sent.contains("hunter2") && !sent.contains("sk-pasted"),
                        "{sent}"
                    );
                })
            });
        });
    })
    .unwrap();
}

#[test]
fn the_user_restarts_a_service_from_the_command_line() {
    saman::entry(|b| {
        with_probe(b, None, |root, _, c, ids, first| {
            let out = holl::proc::Command::new(crate::support::BIN)
                .args(["services", "restart", "index"])
                .env_clear()
                .envs(root.vars())
                .output(b)
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let old = first["pid"].as_u64().expect("a pid");
            running(c, ids, old);
        });
    })
    .unwrap();
}

/// What the probe's METHOD answers to PARAMS.
fn asked(c: &mut Client, id: u64, method: &str, params: Value) -> Value {
    c.send(json!({"id": id, "method": "__test_probe",
        "params": {"service": "index", "method": method, "params": params}}));
    let (answer, _) = c.answer(id);
    answer["result"].clone()
}

/// The `oom_score_adj` of the process PID.
fn oom(b: &saman::Blocking, pid: &str) -> String {
    let path = format!("/proc/{pid}/oom_score_adj");
    let text = eitri::read_file(b, std::path::Path::new(&path), 32).unwrap_or_default();
    String::from_utf8_lossy(&text).trim().to_string()
}

/// Whether the process PID runs (one that ended and was not waited for does not).
fn runs(b: &saman::Blocking, pid: u64) -> bool {
    let path = format!("/proc/{pid}/stat");
    let text = eitri::read_file(b, std::path::Path::new(&path), 4096).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    text.rsplit_once(')')
        .is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z'))
}

// the children of a killed service end before the next one starts; a job's process stays
#[test]
fn the_children_of_a_killed_service_end_and_a_jobs_process_stays() {
    saman::entry(|b| {
        // a low value for the hub to inherit, where this machine lets a process lower its own (nextest runs each test
        // in its own process)
        let me = std::process::id().to_string();
        if let Err(e) = eitri::fs::write(b, format!("/proc/{me}/oom_score_adj"), "100") {
            tracing::info!("oom_score_adj stays: {e}");
        }
        let hub: i32 = oom(b, &me).parse().expect("a value");
        with_probe(b, None, |_, _, c, ids, first| {
            let own = asked(c, 1, "probe/child", json!({"job": false}));
            let job = asked(c, 2, "probe/child", json!({"job": true}));
            let (own, job) = (own.as_u64().expect("a pid"), job.as_u64().expect("a pid"));
            let pid = first["pid"].as_u64().expect("a pid");
            // the service is the one to go when memory runs out, its children are not
            assert_eq!(oom(b, &pid.to_string()), hub.max(500).to_string());
            assert_eq!(oom(b, &own.to_string()), hub.to_string());
            let signal = |pid: u64| {
                let pid = i32::try_from(pid).expect("a pid");
                // SAFETY: a signal to a process that this test's hub started; no memory is touched
                assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
            };
            signal(pid);
            running(c, ids, pid);
            let (own_runs, job_runs) = (runs(b, own), runs(b, job));
            signal(job);
            assert!(!own_runs, "the service's child outlived it");
            assert!(job_runs, "the job's process was ended");
        });
    })
    .unwrap();
}

/// Whether a file under DIR holds TEXT.
fn written(b: &saman::Blocking, dir: &std::path::Path, text: &str) -> Option<std::path::PathBuf> {
    for entry in eitri::fs::read_dir(b, dir).ok()?.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if let Some(found) = written(b, &path, text) {
                return Some(found);
            }
        } else if kind.is_file() {
            let bytes = eitri::read_file(b, &path, 16 << 20).unwrap_or_default();
            if bytes.windows(text.len()).any(|w| w == text.as_bytes()) {
                return Some(path);
            }
        }
    }
    None
}

// a proxy's URL can hold a password: it crosses to a service that declares it as a secret of the link, is not in the
// service's environment, and no file of the hub holds it
#[test]
fn a_proxy_with_a_password_reaches_only_the_link_of_a_service_that_declares_it() {
    saman::entry(|b| {
        const URL: &str = "http://someone:hunter2@proxy.invalid:3128";
        with_probe_env(b, &[("HTTPS_PROXY", URL)], None, |root, _, c, _, _| {
            assert_eq!(
                asked(c, 1, "probe/secrets", json!({})),
                json!({"HTTPS_PROXY": URL})
            );
            assert_eq!(
                asked(c, 2, "probe/env", json!({"name": "HTTPS_PROXY"})),
                Value::Null
            );
            c.send(json!({"id": 3, "method": "status"}));
            let (status, _) = c.answer(3);
            assert!(!status.to_string().contains("hunter2"), "{status}");
            assert_eq!(written(b, root.dir.path(), "hunter2"), None);
        });
    })
    .unwrap();
}

/// A service holds keys (`link/secrets`), so its process is as closed as the hub's: no other process of the user reads
/// its memory or its environment (`server::harden`). This holds for each service of the registry, from its hello on.
#[cfg(target_os = "linux")]
#[test]
fn each_service_of_the_registry_is_closed_to_other_processes() {
    use std::io::BufRead;
    use std::sync::Arc;
    saman::entry(|b| {
        let root = Root::new(b);
        for service in Service::ALL {
            // a new service does not compile here until it is named: it goes into `Service::ALL` too. One that is no
            // process yet is the probe: each service comes through the same start
            let probe = match service {
                Service::Runners => true,
                Service::Index => false,
            };
            let name = service.name();
            let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            ours.set_read_timeout(Some(Duration::from_secs(60)))
                .unwrap();
            let spec = draugr::Spec {
                program: env!("CARGO_BIN_EXE_drgnx").into(),
                args: vec![
                    "service".into(),
                    name.into(),
                    root.dir.path().join("d").join(name).into(),
                    root.dir.path().join("r").join(name).into(),
                    "without-state-file".into(),
                ],
                env: root
                    .vars()
                    .into_iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .chain(probe.then(|| ("DRGNX_TEST_PROBE".into(), name.into())))
                    .collect(),
                cwd: None,
                stdin_null: true,
                pass_fds: vec![draugr::spawn::PassFd {
                    fd: Arc::new(theirs.into()),
                    target: 3,
                }],
                new_session: false,
            };
            saman::block_on_current(async {
                let opts = draugr::spawn::Opts::default();
                let mut child = draugr::spawn::spawn_with(spec, &opts).await.unwrap();
                let mut link = std::io::BufReader::new(ours);
                let mut hello = String::new();
                link.read_line(&mut hello).unwrap();
                assert!(hello.contains(HELLO), "{name}: {hello:?}");
                let pid = child.id();
                let read = eitri::fs::read_to_string(b, format!("/proc/{pid}/environ"));
                assert_eq!(
                    read.map(|_| "it reads").map_err(|e| e.kind()),
                    Err(std::io::ErrorKind::PermissionDenied),
                    "{name}"
                );
                // the end of its link ends it
                drop(link);
                let ended = child.wait_deadline(Duration::from_secs(60)).await.unwrap();
                assert!(ended.is_some(), "{name} did not end with its link");
            });
        }
    })
    .unwrap();
}
