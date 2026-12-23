//! test-pattern: pure (D): a queue on a file with one bad job row, as a restarted hub opens it.

use super::super::super::job::store::{Store, db, row_op};
use super::super::super::job::testkit::{ctx, job};
use super::*;

// [D] pure: `jobs why` of a job whose row cannot be read says that and why; a job that needs it waits, and its chain ends at
// that reason, not at nothing
#[test]
fn why_says_that_a_jobs_row_cannot_be_read() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            {
                let mut s = Store::open(b, &dir.path().join("jobs.db")).unwrap();
                s.enter(job("xbad", &[]), None, &ctx(100)).unwrap();
                s.enter(job("xnext", &["xbad"]), None, &ctx(100)).unwrap();
                s.write_rows(row_op(|c| {
                    c.execute("update job set body = '{' where id = 'xbad'", [])
                        .map(drop)
                        .map_err(db)
                }))
                .unwrap();
            }
            let (q, _rx) = test_queue_unrestored(b, dir.path(), None, false);
            // bounded: a load that fails leaves the queue with no store, and the restore waits for it
            let restored = q.restore_owned(Kept::default(), Default::default());
            stund::real::timeout(std::time::Duration::from_secs(20), restored)
                .await
                .expect("the store loads with one bad row")
                .unwrap();
            let bad = q.why("xbad").await.unwrap();
            assert_eq!(bad.len(), 1, "{bad:?}");
            assert_eq!(bad[0].job, "xbad");
            assert!(bad[0].text.contains("cannot be read"), "{bad:?}");
            let chain = q.why("xnext").await.unwrap();
            let jobs: Vec<&str> = chain.iter().map(|s| s.job.as_str()).collect();
            assert_eq!(jobs, ["xnext", "xbad"], "{chain:?}");
            assert_eq!(chain[1].text, bad[0].text);
        })
    })
    .unwrap();
}
