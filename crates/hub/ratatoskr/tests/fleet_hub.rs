//! A hub inside a fake runner, where it has a user manager, slices and podman of its own and no user's hub, folder or
//! container is near. Rows that run in the runner, not in the harness (test/runners/README.md):
//!
//! ```text
//! ratatoskr jobs check WORKTREE 'fleet=hub:fleet::fleet_hub::'
//! ```

use crate::support::{Hub, Root};
use holl::exec::unit;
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
