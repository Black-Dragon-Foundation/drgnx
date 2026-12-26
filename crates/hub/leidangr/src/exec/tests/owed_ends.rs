//! The end of a job is owed to the hub from the moment the store ends the job until the hub has taken it: no gap in which
//! nobody says that the job is open, none after a restart, and none when a read of the store fails.

use super::*;
use crate::runners::job::store::FAILED_READS;
use crate::runners::queue::Exited;
use std::sync::atomic::Ordering;

/// How long a wait of these rows may take before it is called failed; each waits for an event.
const HANG: Duration = Duration::from_secs(20);

/// More reads than a test makes: each fails until the test sets 0.
const ALL: usize = 1_000_000;

/// A job in D that runs until the file `go` is there, ended in the store before its process ends: the moment between the
/// store's end and the record of it.
async fn ended_in_the_store(r: &Runner, d: &Path) -> String {
    let script = "while [ ! -e go ]; do sleep 0.05; done";
    let s = spec(Starter::User, d, script, Duration::from_secs(60));
    let id = r.start(s).await.unwrap();
    let ended = Exited::new(forseti::Verdict::Pass, 1.0);
    (r.queue().unwrap().ended(&id, ended, 1).await).expect("the store ends it");
    id
}

async fn let_go(d: &Path) {
    eitri::fs::write_async(d.join("go"), "").await.unwrap();
}

/// The end of job ID as the subscribers of ENDS hear it.
async fn told(ends: &mut tokio::sync::broadcast::Receiver<JobEvent>, id: &str) {
    stund::real::timeout(HANG, async {
        while !matches!(ends.recv().await, Ok(JobEvent::Done(d)) if d.id == id) {}
    })
    .await
    .expect("the end is told");
}

/// The store has ended the job and nothing has recorded it yet: the tree is busy.
#[test]
fn a_tree_is_busy_from_the_stores_end_on() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            r.settling();
            let mut ends = r.subscribe();
            let id = ended_in_the_store(&r, d.path()).await;
            assert!(r.busy_in_tree(d.path()).await, "ended and not recorded");
            let_go(d.path()).await;
            told(&mut ends, &id).await;
            assert!(r.busy_in_tree(d.path()).await, "recorded and not taken");
        })
    })
    .unwrap();
}

/// A jobs service that starts again between a job's end and the hub's word still owes the end.
#[test]
fn an_end_that_the_hub_did_not_take_is_owed_after_a_restart() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let first = tokio::runtime::Runtime::new().unwrap();
        let last = first.block_on(async {
            let r = open(b, d.path());
            r.settling();
            run_to_done(&r, d.path(), "true").await;
            r
        });
        last.shutdown_queue(b);
        drop(last);
        first.shutdown_background();
        let second = tokio::runtime::Runtime::new().unwrap();
        second.block_on(async {
            let r = open(b, d.path());
            r.settling();
            r.restored().await;
            assert!(r.busy_in_tree(d.path()).await, "still owed");
        });
    })
    .unwrap();
}

/// The store cannot be read while a job's end is recorded: the end is not lost. The next question about its tree records
/// it.
#[test]
fn an_end_that_met_a_failed_read_is_recorded_later() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            r.settling();
            let mut ends = r.subscribe();
            let id = ended_in_the_store(&r, d.path()).await;
            FAILED_READS.store(ALL, Ordering::SeqCst);
            r.inner.get().unwrap().finish(&id).await;
            FAILED_READS.store(0, Ordering::SeqCst);
            let said = r.ends_degraded();
            assert!(said.len() == 1 && said[0].why.contains(&id), "{said:?}");
            assert!(r.busy_in_tree(d.path()).await, "its end is not lost");
            told(&mut ends, &id).await;
            let_go(d.path()).await;
        })
    })
    .unwrap();
}

/// A store that cannot be read is not a store without the job: the hub's question for the evidence gets the error.
#[test]
fn a_failed_read_is_not_an_unknown_job() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            use crate::port::calls;
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let id = run_to_done(&r, d.path(), "true").await;
            for method in [calls::EVIDENCE, calls::DONE, calls::GET, calls::META] {
                FAILED_READS.store(ALL, Ordering::SeqCst);
                let ask = json!({"id": id, "task": "task:J#1"});
                let answer = crate::port_serve::serve(&r, method, ask).await;
                FAILED_READS.store(0, Ordering::SeqCst);
                assert!(matches!(answer, Some(Err(_))), "{method}: {answer:?}");
            }
        })
    })
    .unwrap();
}
