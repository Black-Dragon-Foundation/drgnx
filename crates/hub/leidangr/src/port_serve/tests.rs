use super::*;
use crate::port::{calls, service};
use serde_json::json;

#[test]
fn a_runner_that_is_not_open_says_so_and_never_no_job() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let r = Runner::with_bus(straumr::Bus::new(straumr::Limits::default()));
        for (method, params) in [
            (calls::GET, json!({"id": "1"})),
            (calls::BUSY_IN_TREE, json!({"top": "/w"})),
            (calls::SLOTS, Value::Null),
        ] {
            let e = serve(&r, method, params)
                .await
                .expect(method)
                .expect_err(method);
            assert_eq!(e.code, runstav::wire::ErrorCode::Unavailable, "{method}");
        }
        // the busy-in of the hub's merge gate has its own name, and a client's row is not one of these
        assert!(serve(&r, "jobs/list", json!({})).await.is_none());
        assert!(
            serve(&r, service::BUSY_IN, json!({"top": "/w"}))
                .await
                .is_none()
        );
    });
}

/// A runner over the folder DIR on the disks DISKS, open or down.
async fn opened(dir: std::path::PathBuf, disks: urdr::disk::Disks) -> std::sync::Arc<Runner> {
    let r = std::sync::Arc::new(Runner::with_bus(straumr::Bus::new(
        straumr::Limits::default(),
    )));
    let open = r.clone();
    crate::clock::blocking(move |b| {
        let hooks = crate::exec::Hooks {
            disks,
            ..crate::exec::Hooks::default()
        };
        open.open(b, dir.join("exec"), hooks);
    })
    .await
    .unwrap();
    r
}

async fn degraded_of(r: &Runner) -> Vec<(String, String)> {
    let answered = serve(r, calls::STATUS, Value::Null).await.expect("a row");
    let status: calls::Status = serde_json::from_value(answered.expect("answered")).unwrap();
    status
        .degraded
        .into_iter()
        .map(|row| (row.kind, row.why))
        .collect()
}

#[test]
fn status_answers_why_the_runners_are_down() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("jobs.db");
        crate::clock::blocking(move |b| eitri::fs::create_dir_all(b, store).expect("made"))
            .await
            .unwrap();
        let r = opened(dir.path().to_path_buf(), Default::default()).await;
        let rows = degraded_of(&r).await;
        assert!(
            rows.iter()
                .any(|(kind, why)| kind == "down" && why.contains("jobs.db")),
            "{rows:?}"
        );
    })
}

#[test]
fn status_says_that_the_job_store_waits_for_its_disk() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let disks = urdr::disk::Disks::default();
        let r = opened(dir.path().to_path_buf(), disks.clone()).await;
        let before = degraded_of(&r).await;
        assert!(before.iter().all(|(kind, _)| kind != "disk"), "{before:?}");
        // a second store of that name on a disk of its own, saturated
        let slow = disks.join_device(u64::MAX, "state/jobs.db").unwrap();
        slow.report(
            crate::clock::now(),
            Some((2, urdr::pressure::PressureWhy::CommitSlow { ms: 900 })),
        );
        let rows = degraded_of(&r).await;
        assert!(
            rows.iter()
                .any(|(kind, why)| kind == "disk" && why.contains("900 ms")),
            "{rows:?}"
        );
    })
}
