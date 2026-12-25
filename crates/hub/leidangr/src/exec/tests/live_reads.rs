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
            let row = r.get(&running).await.unwrap().unwrap();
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

/// A page of the list reads the records of its own jobs only, and one more that tells that jobs follow.
#[test]
fn a_page_of_the_list_reads_only_its_records() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let r = one_slot(b, d.path());
            let mut newest_first = vec![];
            for _ in 0..5 {
                let id = r.start(agents(d.path(), "true")).await.unwrap();
                ended(&r, &id).await;
                newest_first.insert(0, id);
            }
            let mut page = runstav::page::Page {
                limit: 2,
                after: None,
            };
            let before = crate::runners::job::store::RECORDS_ASKED
                .load(std::sync::atomic::Ordering::Relaxed);
            let (rows, info) = r.list_page(None, false, &page, "t").await.unwrap();
            let read = crate::runners::job::store::RECORDS_ASKED
                .load(std::sync::atomic::Ordering::Relaxed)
                - before;
            assert_eq!(read, 3, "records read for a page of two");
            let ids: Vec<_> = rows.iter().map(|row| row.id.clone()).collect();
            assert_eq!(ids, newest_first[..2]);
            assert_eq!(info.remaining, Some(3));
            let next = info.next.expect("jobs follow");
            page = runstav::page::Page::resolve(Some(2), Some(&next), 2, 2, "t").unwrap();
            let (rows, info) = r.list_page(None, false, &page, "t").await.unwrap();
            let ids: Vec<_> = rows.iter().map(|row| row.id.clone()).collect();
            assert_eq!(ids, newest_first[2..4]);
            assert_eq!(info.remaining, Some(1));
            r.stop_tasks().await;
            blocking(b, move |b| r.shutdown_queue(b));
        });
    })
    .unwrap();
}

/// The records of ended jobs come from a reader of the store's file, so a read of them does not stand in the writer's
/// line: a writer that takes no batch (a slow disk) holds no list and no read of an ended job.
#[test]
fn an_ended_record_is_read_while_the_writer_stands() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let r = one_slot(b, d.path());
            let id = r.start(agents(d.path(), "true")).await.unwrap();
            ended(&r, &id).await;
            let queue = r.inner.get().expect("the runner is open").queue.clone();
            let hold = queue.pause_writer(b);
            let bound = Duration::from_secs(5);
            let page = stund::real::timeout(bound, queue.ended_records(vec![id.clone()]))
                .await
                .expect("a page of ended records waits for no write")
                .unwrap();
            assert_eq!(page.len(), 1, "{page:?}");
            let one = stund::real::timeout(bound, queue.job(&id))
                .await
                .expect("a read of one ended job waits for no write")
                .unwrap()
                .expect("an ended job");
            assert!(one.phase.ended().is_some(), "{one:?}");
            hold.release();
            r.stop_tasks().await;
            blocking(b, move |b| r.shutdown_queue(b));
        });
    })
    .unwrap();
}
