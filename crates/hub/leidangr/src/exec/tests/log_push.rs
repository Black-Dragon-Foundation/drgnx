//! The pushed log of a job that ran here (jobs panel, D3): `Runner::follow_log` gives a connection the job's log as
//! chunks, and the end after them.
//!
//! test-pattern: [D] pure: a runner over a temporary folder; a connection is a channel the test reads.

use super::*;
use crate::exec::feed::{Delivery, FeedEvent, Sink};

/// A sink that sends each event to the channel RX reads.
fn channel() -> (Sink, tokio::sync::mpsc::UnboundedReceiver<FeedEvent>) {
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

/// The events of RX up to the first that is an end, each chunk's text in `.0`; WHEN runs after each chunk.
async fn until_end(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<FeedEvent>,
    mut when: impl FnMut(&str),
) -> (String, runstav::methods::exec::LogEnd) {
    let mut text = String::new();
    loop {
        match crate::clock::timeout(Duration::from_secs(30), rx.recv()).await {
            Ok(Some(FeedEvent::Chunk(c))) => {
                text.push_str(&c.text);
                when(&text);
            }
            Ok(Some(FeedEvent::End(e))) => return (text, e),
            other => panic!("no end of the log; so far {text:?}, then {other:?}"),
        }
    }
}

/// [D] A job that ran here: its connection hears what the job printed and then the end, whether the job was still
/// running or had ended when it asked.
#[test]
fn a_local_jobs_log_is_pushed() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let id = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    "echo plain-out",
                    Duration::from_secs(30),
                ))
                .await
                .unwrap();
            let (sink, mut rx) = channel();
            let s = r.follow_log(1, &id, 0, sink).await.unwrap();
            assert_eq!(s.pruned, None);
            let (text, end) = until_end(&mut rx, |_| {}).await;
            assert!(text.contains("plain-out"), "{text:?}");
            assert_eq!(end.id, id);
            assert_eq!(end.status, ExecStatus::Done);
            assert_eq!(end.end, text.len() as u64);
            // after the end nothing follows: it was the last event
            assert!(rx.try_recv().is_err());
        })
    })
    .unwrap();
}

/// [D] A keyed job's log goes through the redactor before the feed: a chunk is never sent with the key in it, and it is
/// sent while the job runs (the job waits for a file the test makes once the first chunk came).
#[test]
fn a_keyed_local_jobs_log_is_pushed_redacted() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let value = "kv-Zr81q3";
            let r = super::open_with(
                b2,
                d.path(),
                Hooks {
                    key_bin: Some(fake_key(b2, d.path(), value)),
                    ..hooks()
                },
            );
            r.queue().unwrap().keys().take([(
                "TOKEN".to_string(),
                secrecy::SecretString::from(value.to_string()),
            )]);
            let go = d.path().join("go");
            let script = format!(
                "echo \"out=$TOKEN.\"; while [ ! -e '{}' ]; do sleep 0.05; done; echo end",
                go.display()
            );
            let mut s = spec(Starter::User, d.path(), &script, Duration::from_secs(60));
            s.place.keys = vec!["TOKEN".into()];
            let id = r.start(s).await.unwrap();
            let (sink, mut rx) = channel();
            r.follow_log(1, &id, 0, sink).await.unwrap();
            let mask = "*".repeat(value.len());
            let (text, end) = until_end(&mut rx, |so_far| {
                if so_far.contains(&format!("out={mask}.")) {
                    // the job still runs: the end is not sent yet
                    let go = go.clone();
                    super::on_thread(b2, move |b| hlaup::write(b, &go, "go")).unwrap();
                }
            })
            .await;
            assert!(!text.contains(value), "{text:?}");
            assert!(text.contains(&format!("out={mask}.")), "{text:?}");
            assert!(text.ends_with("end\n"), "{text:?}");
            assert_eq!(end.status, ExecStatus::Done);
        })
    })
    .unwrap();
}
