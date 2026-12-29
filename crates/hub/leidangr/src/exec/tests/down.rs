//! The runners whose job store did not open: down, with the reason, for every call.

use super::*;

/// A job store that cannot open (the hub's start meets a file it cannot use) is no panic: the runners are down with the
/// reason, and every call that needs them is refused with it (audit F3).
#[test]
fn a_queue_that_does_not_open_leaves_the_runners_down_with_the_reason() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            // a folder where the file belongs: SQLite cannot open it
            eitri::fs::create_dir_async(d.path().join("jobs.db"))
                .await
                .unwrap();
            let r = Arc::new(open(b2, d.path()));
            assert!(!r.is_open(), "the queue did not open");
            let why = r.down().expect("the runners are down").to_string();
            assert!(why.contains("the job store"), "{why}");
            let refusal = r.inner().err().expect("a call is refused");
            assert!(
                refusal.message.contains("the runners are down") && refusal.message.contains(&why),
                "{}",
                refusal.message
            );
            // the hub's own question keeps the cause: an answer that only says "unavailable" tells no one what to repair
            let status =
                crate::port_serve::serve(&r, crate::port::calls::STATUS, serde_json::Value::Null)
                    .await
                    .expect("a call of the hub")
                    .expect("the status of runners that are down is a row");
            let down = &status["degraded"][0];
            assert_eq!(down["kind"], "down", "{status}");
            assert!(
                down["why"].as_str().is_some_and(|said| said.contains(&why)),
                "{status}"
            );
            // a call that needs the runners is refused over the wire with the same cause
            let list =
                crate::port_serve::serve(&r, crate::port::calls::LIVE, serde_json::Value::Null)
                    .await
                    .expect("a call of the hub")
                    .expect_err("the runners are down");
            assert_eq!(list.code, runstav::wire::ErrorCode::Unavailable);
            assert!(list.message.contains(&why), "{}", list.message);
            // a second open changes nothing
            let (again, exec) = (r.clone(), d.path().join("exec"));
            blocking(b2, move |b| again.open(b, exec, hooks()));
            assert_eq!(r.down(), Some(why.as_str()));
        })
    })
    .unwrap();
}
