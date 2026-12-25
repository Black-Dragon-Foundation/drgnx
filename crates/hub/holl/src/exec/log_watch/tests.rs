//! The pushed log of a job whose process writes its own log (`exec::log_watch`), and the end of a subscription with its
//! connection (`Front::gone`).
//!
//! test-pattern: [D] pure: a runner over a temporary folder, the OS's real file events; a connection is a channel.

use super::watch;
use crate::exec::feed::{Delivery, FeedEvent, Sink};
use crate::exec::{CheckKind, ExecSpec, Hooks, Runner, Starter, UserJob};
use crate::runners::queue::Placement;
use runstav::methods::exec::ExecStatus;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

type Events = tokio::sync::mpsc::UnboundedReceiver<FeedEvent>;

/// A sink that sends each event to the channel the second value reads; it is gone when the feed drops it.
fn channel() -> (Sink, Events) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let sink: Sink = Box::new(move |e| {
        if tx.send(e.clone()).is_ok() {
            Delivery::Sent
        } else {
            Delivery::Gone
        }
    });
    (sink, rx)
}

fn spec(cwd: &Path, script: &str) -> ExecSpec {
    ExecSpec {
        worktree: None,
        starter: Starter::User,
        cwd: cwd.to_path_buf(),
        argv: vec!["sh".into(), "-c".into(), script.into()],
        timebox: Duration::from_secs(60),
        kind: CheckKind::Other,
        container: None,
        user: UserJob::default(),
        place: Placement {
            local_only: true,
            ..Placement::default()
        },
    }
}

fn open(b: &saman::Blocking, r: &Runner, root: &Path) {
    r.open(
        b,
        root.join("exec"),
        Hooks {
            systemd: false,
            log_watch: Some(Arc::new(watch)),
            ..Hooks::default()
        },
    );
}

/// The next event of RX, within 30 s of real time.
async fn next(rx: &mut Events) -> Option<FeedEvent> {
    crate::clock::real_timeout(Duration::from_secs(30), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("no event within 30 s"))
}

/// [D] A job that runs here and has no keys writes its log itself: its first line reaches the connection while the job
/// still runs (the job waits for a file the test makes once the chunk came), and the end comes after the last line.
#[test]
fn a_plain_local_jobs_chunk_arrives_before_the_job_ends() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = Arc::new(Runner::default());
        let (r2, at) = (r.clone(), d.path().to_owned());
        crate::clock::blocking(move |b| open(b, &r2, &at))
            .await
            .unwrap();
        let go = d.path().join("go");
        let id = r
            .start(spec(
                d.path(),
                &format!(
                    "echo first-line; while [ ! -e '{}' ]; do sleep 0.05; done; echo last-line",
                    go.display()
                ),
            ))
            .await
            .unwrap();
        let (sink, mut rx) = channel();
        r.follow_log(1, &id, 0, sink).await.unwrap();
        let mut text = String::new();
        while !text.contains("first-line") {
            match next(&mut rx).await {
                Some(FeedEvent::Chunk(c)) => text.push_str(&c.text),
                other => panic!("the first line did not come while the job ran: {other:?}"),
            }
        }
        // the job waits for the file: it has not ended, and no end was sent
        assert!(!eitri::fs::present_async(&go).await);
        assert!(rx.try_recv().is_err());
        eitri::fs::write_async(&go, "go").await.unwrap();
        let end = loop {
            match next(&mut rx).await {
                Some(FeedEvent::Chunk(c)) => text.push_str(&c.text),
                Some(FeedEvent::End(e)) => break e,
                other => panic!("unexpected {other:?}"),
            }
        };
        assert!(text.ends_with("last-line\n"), "{text:?}");
        assert_eq!(end.status, ExecStatus::Done);
        assert_eq!(end.end, text.len() as u64);
    })
}

/// [D] The runner holds no subscriber for a closed connection: when the hub's word of it reaches the runner, the feed
/// drops its subscription (the sink is dropped, so the channel the test reads closes).
#[test]
fn a_subscription_ends_when_its_connection_closes() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let f = Arc::new(crate::runner::graph_plan_tests::front(d.path()).await);
        let (f2, at) = (f.clone(), d.path().to_owned());
        crate::clock::blocking(move |b| open(b, &f2.core.exec, &at))
            .await
            .unwrap();
        let go = d.path().join("go");
        let id = f
            .core
            .exec
            .start(spec(
                d.path(),
                &format!(
                    "echo before; while [ ! -e '{}' ]; do sleep 0.05; done",
                    go.display()
                ),
            ))
            .await
            .unwrap();
        let (sink, mut rx) = channel();
        f.core.exec.follow_log(7, &id, 0, sink).await.unwrap();
        // another connection's subscription stays
        let (other, mut other_rx) = channel();
        f.core.exec.follow_log(8, &id, 0, other).await.unwrap();
        f.core.exec.conn_closed(7);
        // connection 7's sink is dropped: its channel ends (after what it was sent before)
        while next(&mut rx).await.is_some() {}
        // connection 8 still follows: the job's end reaches it
        eitri::fs::write_async(&go, "go").await.unwrap();
        loop {
            match next(&mut other_rx).await {
                Some(FeedEvent::End(_)) => break,
                Some(_) => {}
                None => panic!("connection 8 lost its subscription"),
            }
        }
        f.end_now().await;
    })
}
