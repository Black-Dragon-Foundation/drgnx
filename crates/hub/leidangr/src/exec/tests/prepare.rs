//! The hub's own calls answered from the runner's store, and the end of the jobs service's run.

use super::*;
use crate::port::calls;
use crate::port_serve::serve;
use serde_json::{Value, json};

const HANG: Duration = Duration::from_secs(20);

async fn ran(r: &Runner, cwd: &Path) -> String {
    let mut events = r.subscribe();
    let id = r
        .start(spec(Starter::User, cwd, "true", Duration::from_secs(60)))
        .await
        .unwrap();
    stund::real::timeout(HANG, async {
        loop {
            if let Ok(JobEvent::Done(d)) = events.recv().await
                && d.id == id
            {
                return;
            }
        }
    })
    .await
    .expect("the job ended");
    id
}

async fn answer(r: &Runner, method: &str, params: Value) -> Value {
    serve(r, method, params).await.expect(method).expect(method)
}

#[test]
fn the_hubs_calls_answer_from_the_runners_store() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), hooks());
            let id = ran(&r, d.path()).await;
            let of = json!({"id": id});
            assert_eq!(answer(&r, calls::GET, of.clone()).await["id"], id.as_str());
            assert_eq!(answer(&r, calls::DONE, of.clone()).await["exit"], 0);
            // an ended job is not one that lost its process
            assert_eq!(answer(&r, calls::PROCESS_GONE, of.clone()).await, false);
            assert_eq!(answer(&r, calls::META, of.clone()).await["argv"][0], "sh");
            // a job that ended waits for no one, and the user started it: it is in neither answer
            assert_eq!(answer(&r, calls::LIVE, Value::Null).await, json!([]));
            let first = json!({"after": null});
            assert_eq!(answer(&r, calls::ENDED, first).await, json!([[], false]));
            assert!(answer(&r, calls::SLOTS, Value::Null).await["total"].as_u64() > Some(0));
            let top = json!({"top": d.path()});
            assert_eq!(answer(&r, calls::BUSY_IN_TREE, top).await, false);
            assert_eq!(
                answer(&r, calls::GET, json!({"id": "999"})).await,
                Value::Null
            );
        });
    })
    .unwrap();
}

#[test]
fn after_prepare_stop_no_job_starts_and_the_store_is_closed() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), hooks());
            r.prepare_stop().await;
            let refused = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    "true",
                    Duration::from_secs(60),
                ))
                .await;
            assert!(refused.is_err(), "a start after the stop");
            assert!(r.queue().unwrap().work_ends().await.is_err(), "the store");
            // a second call does nothing
            r.prepare_stop().await;
        });
    })
    .unwrap();
}

#[test]
fn status_names_the_job_that_a_restart_would_cut() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), hooks());
            let id = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    "sleep 30",
                    Duration::from_secs(60),
                ))
                .await
                .unwrap();
            let status = answer(&r, calls::STATUS, Value::Null).await;
            assert_eq!(status["busy"], json!([format!("job:{id}")]), "{status}");
            r.stop(&id).await.unwrap();
            let status = answer(&r, calls::STATUS, Value::Null).await;
            assert_eq!(status["busy"], json!([]), "{status}");
            assert_eq!(status["degraded"], json!([]), "{status}");
        });
    })
    .unwrap();
}

// an error of the runner's store keeps its kind on the way to the hub: a wrong id is not an internal fault
#[test]
fn an_error_of_a_call_of_the_hub_keeps_its_kind() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), hooks());
            let params = json!({"id": "999", "machine": "local", "by": "user"});
            let e = serve(&r, calls::MOVE, params)
                .await
                .expect("a call of the hub")
                .expect_err("no such job");
            let kind = crate::port::villa_of(e).kind();
            assert_eq!(kind, villa::Kind::Invalid);
        });
    })
    .unwrap();
}
