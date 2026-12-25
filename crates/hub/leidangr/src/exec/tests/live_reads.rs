//! What one change of the job store makes the follower of the live jobs read: the live jobs and no ended one. The
//! follower reads at every change, so a read of the ended jobs there costs a processor core. test-pattern: [D] a runner
//! over its own store.

use super::*;

#[test]
fn a_change_of_the_store_reads_no_ended_job() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let r = open(b, d.path());
            for _ in 0..3 {
                let id = r
                    .start(spec(
                        Starter::Session("s1".into()),
                        d.path(),
                        "true",
                        Duration::from_secs(60),
                    ))
                    .await
                    .unwrap();
                ended(&r, &id).await;
            }
            let running = r
                .start(spec(
                    Starter::Session("s1".into()),
                    d.path(),
                    "sleep 600",
                    Duration::from_secs(900),
                ))
                .await
                .unwrap();
            let queue = r.inner.get().expect("the runner is open").queue.clone();
            let row = r.get(&running).await.unwrap();
            assert_eq!(row.status, ExecStatus::Running, "{row:?}");
            let before = queue.records_given();
            let live = r.live().all();
            assert_eq!(
                (live["s1"].len(), queue.records_given() - before),
                (1, 1),
                "one job runs, and its record alone is read: {live:?}"
            );
            r.stop(&running).await.unwrap();
            r.stop_tasks().await;
            blocking(b, move |b| r.shutdown_queue(b));
        });
    })
    .unwrap();
}
