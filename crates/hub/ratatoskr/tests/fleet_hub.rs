//! A hub inside a fake runner, where it has a user manager, slices and podman of its own and no user's hub, folder or
//! container is near. Rows that run in the runner, not in the harness (test/runners/README.md):
//!
//! ```text
//! ratatoskr jobs check WORKTREE 'fleet=hub:fleet::fleet_hub::'
//! ```

use crate::support::{Hub, Root, ask};
use holl::exec::unit;
use serde_json::json;
use std::path::Path;
use std::time::Duration;

/// The candidate's hub, which the stage puts in the runners' share.
const HUB: &str = "/fleet/share/ratatoskr";

/// The hub starts, answers `status` as itself, and ends at its SIGTERM.
#[test]
#[ignore = "fleet"]
fn a_hub_starts_in_a_fake_runner_and_answers_status() {
    saman::entry(|b| {
        let root = Root::new(b);
        let mut hub = Hub::start_from(b, Path::new(HUB), &root, 1, &[]);
        hub.wait_ready(b, &root.socket(b));
        let out = holl::proc::Command::new(HUB)
            .args(["status", "--json"])
            .env_clear()
            .envs(root.vars())
            .output(b)
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{said}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let status: serde_json::Value = serde_json::from_str(&said).expect(&said);
        assert_eq!(status["pid"], hub.pid(), "{said}");
        hub.end(b);
    })
    .unwrap();
}

/// A job whose hub is gone ends a little after its time box: its scope ends it (real systemd), and it leaves no exit.
#[test]
#[ignore = "fleet"]
fn a_scope_ends_a_job_past_its_time_box_with_no_hub() {
    saman::entry(|b| {
        assert!(unit::systemd_user(b), "a user systemd (the fake runner's)");
        saman::Executor::new(2).unwrap().block_on(async move {
            let d = tempfile::tempdir().unwrap();
            let id = "xbox";
            let spec = unit::wrap(
                draugr::Spec {
                    program: "sleep".into(),
                    args: vec!["600".into()],
                    env: vec![],
                    cwd: None,
                    stdin_null: true,
                    pass_fds: vec![],
                    new_session: false,
                },
                d.path(),
                Some(unit::Scope {
                    name: &unit::unit_name(id),
                    memory: "256M",
                    slice: &unit::job_slice_name(id),
                    time_box: Some(Duration::from_secs(1)),
                }),
                None,
                &holl::shell_env::ShellEnv::default(),
            );
            let began = stund::Instant::now();
            let mut job = draugr::spawn_pinned(spec).await.unwrap();
            unit::go(&mut job, "1.1").await.unwrap();
            let limit = Duration::from_secs(1 + unit::BOX_SLACK_S);
            let ended = stund::timeout(limit + Duration::from_secs(60), job.wait()).await;
            let took = began.elapsed();
            assert!(ended.is_ok(), "nothing ended the job within {took:?}");
            assert!(took >= limit, "ended too early, after {took:?}");
            assert_eq!(unit::read_exit(b, d.path()), None);
        })
    })
    .unwrap();
}

/// What `services/list` says of the jobs service, once it runs as another process than NOT.
fn jobs_service(b: &saman::Blocking, socket: &Path, not: u64) -> u64 {
    skuld::wait_until("the jobs service runs", 60, || {
        let listed = ask(b, socket, "services/list", json!({}))?;
        let all = listed["result"]["services"].as_array()?;
        let runners = all.iter().find(|s| s["service"] == "runners")?;
        runners["pid"]
            .as_u64()
            .filter(|pid| runners["state"] == "running" && *pid != not)
    })
}

/// The process whose command line is `sleep SECONDS`.
fn sleeper(b: &saman::Blocking, seconds: &str) -> Option<i32> {
    let wanted = format!("sleep\0{seconds}\0").into_bytes();
    eitri::fs::read_dir(b, "/proc")
        .ok()?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok())
        .find(|pid| {
            eitri::fs::read(b, format!("/proc/{pid}/cmdline")).is_ok_and(|line| line == wanted)
        })
}

fn read_of(b: &saman::Blocking, pid: i32, file: &str) -> String {
    eitri::fs::read_to_string(b, format!("/proc/{pid}/{file}")).unwrap_or_default()
}

/// With systemd a job is a child in a scope of its own: the jobs service is killed two times, the job stays the same
/// process, the service that starts next has it as running, and its stop ends it.
#[test]
#[ignore = "fleet"]
fn a_job_goes_on_when_its_jobs_service_is_killed_two_times() {
    saman::entry(|b| {
        assert!(unit::systemd_user(b), "a user systemd (the fake runner's)");
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start_from(b, Path::new(HUB), &root, 1, &[]);
        hub.wait_ready(b, &socket);
        let mut pid = jobs_service(b, &socket, 0);
        let start = json!({"argv": ["sleep", "86123"], "cwd": root.dir.path().join("h")});
        let started = ask(b, &socket, "exec/start", start).expect("answered");
        let id = started["result"]["id"].as_str().expect("an id").to_owned();
        let job = skuld::wait_until("the job's process", 60, || sleeper(b, "86123"));
        let cgroup = read_of(b, job, "cgroup");
        assert!(
            cgroup.contains(&unit::unit_name(&id)),
            "not in its scope: {cgroup}"
        );
        assert_ne!(read_of(b, job, "oom_score_adj").trim(), "500");
        let status = |b: &saman::Blocking| {
            let said = ask(b, &socket, "exec/get", json!({"id": id}))?;
            said["result"]["status"].as_str().map(str::to_owned)
        };
        for kill in 1..=2 {
            let gone = i32::try_from(pid).expect("a pid");
            // SAFETY: a signal to the process that the hub names as its jobs service; no memory is touched
            assert_eq!(unsafe { libc::kill(gone, libc::SIGKILL) }, 0);
            pid = jobs_service(b, &socket, pid);
            skuld::wait_until("the job runs on", 60, || {
                (status(b).as_deref() == Some("running")).then_some(())
            });
            assert_eq!(
                sleeper(b, "86123"),
                Some(job),
                "kill {kill}: another process"
            );
        }
        let stopped = ask(b, &socket, "exec/stop", json!({"id": id})).expect("answered");
        assert!(stopped["result"].is_object(), "{stopped}");
        skuld::wait_until("the job's process is gone", 60, || {
            sleeper(b, "86123").is_none().then_some(())
        });
        hub.end(b);
    })
    .unwrap();
}

/// J7 item 7: the jobs service is killed two times, and then ends as the kernel ends a process when memory runs out,
/// which takes the service and nothing of a job; the check of a project goes through all three and ends green, its job
/// run one time on its runner.
#[test]
#[ignore = "fleet"]
fn a_check_ends_green_over_three_ends_of_the_jobs_service() {
    saman::entry(|b| {
        let on = crate::fleet_real_path::on_a_runner_in(b, Root::new(b));
        let pack = format!(
            "jobs = 1\nproject = \"kills\"\ndefault-pipeline = \"all\"\n\n[toolchains.base]\nimage = \"{}\"\n\n\
             [[stage]]\nname = \"ok\"\ntoolchain = \"base\"\nrun = [\"sleep\", \"90\"]\ninputs = [\"README\"]\n\n\
             [pipelines]\nall = [\"ok\"]\n",
            on.image
        );
        let files = [("README", "kills\n"), (".drgnx/jobs.toml", pack.as_str())];
        let wt = on.project(b, "kills", &files);
        let socket = on.root.socket(b);
        let words = ["jobs", "check", wt.to_str().unwrap(), "tag=kills"];
        let (rc, text) = crate::fleet_real_path::cli(b, &on.root, &on.bin, &wt, &words);
        assert_eq!(rc, 0, "{text}");
        let runs = |b: &saman::Blocking| {
            let listed = ask(b, &socket, "exec/list", json!({}))?;
            let all = listed["result"]["jobs"].as_array()?;
            all.iter()
                .any(|j| j["tag"] == "kills" && j["status"] == "running")
                .then_some(())
        };
        skuld::wait_until("the check's job runs", 300, || runs(b));
        let mut pid = jobs_service(b, &socket, 0);
        for end in 1..=3 {
            // the service is the one that the kernel picks when memory runs out: its value is above the hub's
            let score = |pid: u64| {
                let pid = i32::try_from(pid).expect("a pid");
                let text = read_of(b, pid, "oom_score_adj");
                text.trim().parse::<i32>().expect("a value")
            };
            assert!(score(pid) > score(u64::from(on.hub.pid())), "end {end}");
            let gone = i32::try_from(pid).expect("a pid");
            // SAFETY: a signal to the process that the hub names as its jobs service; no memory is touched
            assert_eq!(unsafe { libc::kill(gone, libc::SIGKILL) }, 0);
            pid = jobs_service(b, &socket, pid);
            skuld::wait_until("the job runs on", 120, || runs(b));
        }
        let (_out, results) = on.check(b, &wt, "kills", &[]);
        assert_eq!(results, ["ok rc=0"]);
        let (_root, store, ran) = on.end(b);
        assert_eq!(ran.len(), 1, "one job ran on rone: {:?}", store.jobs());
        let job = store.jobs().into_iter().find(|j| j.id == ran[0]).unwrap();
        assert_eq!(job.attempt, 1, "{:?}", job.phase);
    })
    .unwrap();
}
