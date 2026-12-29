//! One job for one request: a start that comes again, because its answer was lost, gives the job it made.

use super::*;
use crate::runners::job::publish::Request;

fn request(req: &str, what: &str) -> Request {
    Request {
        req: req.into(),
        what: what.into(),
    }
}

async fn start(r: &Runner, cwd: &Path, request: Request) -> Result<String, Refusal> {
    let spec = spec(Starter::User, cwd, "sleep 30", Duration::from_secs(60));
    r.start_once(spec, request).await
}

async fn jobs(r: &Runner) -> usize {
    r.list(None, false).await.expect("the jobs").len()
}

// the first start got through and only its answer was lost: the second ask makes no second job, also while the first
// still runs, and also after the job ended
#[test]
fn a_request_that_comes_again_gets_the_first_job() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), hooks());
            let (a, b) = tokio::join!(
                start(&r, d.path(), request("q1", "w")),
                start(&r, d.path(), request("q1", "w"))
            );
            let first = a.expect("started");
            assert_eq!(b.expect("the same start"), first);
            assert_eq!(jobs(&r).await, 1);
            r.stop(&first).await.unwrap();
            let again = start(&r, d.path(), request("q1", "w")).await;
            assert_eq!(again.expect("an ended job is answered too"), first);
            assert_eq!(jobs(&r).await, 1);
            let other = start(&r, d.path(), request("q2", "w")).await.unwrap();
            assert_ne!(other, first, "another request is another job");
            r.stop(&other).await.unwrap();
        });
    })
    .unwrap();
}

#[test]
fn a_request_id_with_other_content_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), hooks());
            let first = start(&r, d.path(), request("q1", "w")).await.unwrap();
            let other = start(&r, d.path(), request("q1", "other")).await;
            assert!(other.is_err(), "{other:?}");
            assert_eq!(jobs(&r).await, 1);
            r.stop(&first).await.unwrap();
        });
    })
    .unwrap();
}

// the record is in the job store with the job, so a new run of the service knows it
#[test]
fn a_request_is_known_after_a_restart() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), hooks());
            let first = start(&r, d.path(), request("q1", "w")).await.unwrap();
            r.stop(&first).await.unwrap();
            r.prepare_stop().await;
            drop(r);
            let r = open_with(b, d.path(), hooks());
            let again = start(&r, d.path(), request("q1", "w")).await;
            assert_eq!(again.expect("known"), first);
            assert_eq!(jobs(&r).await, 1);
        });
    })
    .unwrap();
}
