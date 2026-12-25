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
            let r = one_slot(b, d.path());
            for _ in 0..3 {
                let id = r.start(agents(d.path(), "true")).await.unwrap();
                ended(&r, &id).await;
            }
            let running = r.start(agents(d.path(), "sleep 600")).await.unwrap();
            let row = r.get(&running).await.unwrap();
            assert_eq!(row.status, ExecStatus::Running, "{row:?}");
            let queue = r.inner.get().expect("the runner is open").queue.clone();
            let before = queue.records_given();
            let live = r.live().all();
            assert_eq!(
                (live["S1"].len(), queue.records_given() - before),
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

/// A list of all reads the ended jobs from the store's file: the owner's list carries their ids and no record.
#[test]
fn a_list_of_all_takes_no_ended_record_from_the_owner() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let r = one_slot(b, d.path());
            let mut done = vec![];
            for _ in 0..3 {
                let id = r.start(agents(d.path(), "true")).await.unwrap();
                ended(&r, &id).await;
                done.push(id);
            }
            let running = r.start(agents(d.path(), "sleep 600")).await.unwrap();
            let queue = r.inner.get().expect("the runner is open").queue.clone();
            let listed = queue.listed(false, 0).await.unwrap();
            assert_eq!(
                listed
                    .jobs
                    .iter()
                    .filter(|j| j.phase.ended().is_some())
                    .count(),
                0,
                "the owner hands out no ended record"
            );
            let all = r.list(None, false).await.unwrap();
            let mut ids: Vec<_> = all.iter().map(|row| row.id.clone()).collect();
            ids.sort();
            let mut want = done.clone();
            want.push(running.clone());
            want.sort();
            assert_eq!(ids, want, "every job is in the list of all");
            let one = queue.job(&done[0]).await.unwrap().expect("an ended job");
            assert!(one.phase.ended().is_some(), "{one:?}");
            r.stop(&running).await.unwrap();
            r.stop_tasks().await;
            blocking(b, move |b| r.shutdown_queue(b));
        });
    })
    .unwrap();
}
