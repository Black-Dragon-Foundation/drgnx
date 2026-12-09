//! The sessions' port against a real store in a temporary folder: a session's writes, their causes, its one writer and the
//! refusal of an ended session's write.

use super::*;
use skra::{Event, StreamId, TaskId, Version};
use spor::{Cause, WriterKind};
use std::path::PathBuf;

fn run<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

fn open_service(b: &saman::Blocking, dir: &Path) -> Arc<Service> {
    Arc::new(
        Service::open(
            b,
            &dir.join("streams"),
            straumr::Bus::new(straumr::Limits::default()),
        )
        .unwrap(),
    )
}

fn alive() -> Ended {
    Arc::new(|_| false)
}

fn cause(step: &str) -> Cause {
    Cause {
        session: Some("a1".into()),
        step: Some(step.into()),
        task: Some("7".into()),
        decision: Some("decision:4".into()),
        ..Cause::default()
    }
}

async fn events_of(svc: &Service, s: StreamId) -> Vec<Event> {
    svc.call(move |b, st| st.events(b, s, None, &Version::default()))
        .await
        .unwrap()
        .unwrap()
}

async fn opened(svc: &Arc<Service>, root: &Path) {
    svc.open_project(root, "main").await.unwrap();
}

/// A session's write lands in the stream of its task, as the session's own writer, with the whole cause (session, step,
/// task, decision) on the batch's row, whether the hub records it before it lands (`on_agent_write`) or claims the
/// file the agent wrote (`claim`).
#[test]
fn an_agents_step_write_carries_its_cause_into_the_stream() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root: PathBuf = d.path().join("work");
        std::fs::create_dir_all(&root).unwrap();
        let svc = open_service(d.path());
        opened(&svc, &root).await;
        let tree = Sessions::new(svc.clone(), alive())
            .of_tree(&root)
            .expect("a checkout the editor opened");
        tree.on_agent_write("a.txt", b"one\n", "a1", cause("3"), 10.5)
            .unwrap();
        eitri::fs::write_async(root.join("b.txt"), "two\n")
            .await
            .unwrap();
        tree.claim(&["b.txt".to_string()], false, "a1", cause("4"), 11.0)
            .unwrap();
        let s = svc.stream_for(Some(TaskId(7)), "main").await.unwrap();
        let takes = svc
            .call(move |b, st| st.takes(b, s))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(takes.len(), 2, "one take for each write: {takes:?}");
        assert_eq!(takes[0].cause, cause("3"));
        assert_eq!(takes[1].cause, cause("4"), "a claim keeps the task too");
        let text = svc
            .call(move |b, st| {
                (
                    st.text(b, s, Path::new("a.txt")),
                    st.text(b, s, Path::new("b.txt")),
                )
            })
            .await
            .unwrap();
        assert_eq!(text.0.unwrap().as_deref(), Some(b"one\n".as_slice()));
        assert_eq!(text.1.unwrap().as_deref(), Some(b"two\n".as_slice()));
        for e in events_of(&svc, s).await {
            assert_eq!(e.task, Some(TaskId(7)), "{e:?}");
        }
    })
}

/// A session is one writer: its resume (a new epoch, so a new port object over the same service) writes as the same
/// `WriterId`, and the registry holds one agent writer for it.
#[test]
fn a_session_keeps_one_writer_across_epochs() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        std::fs::create_dir_all(&root).unwrap();
        let svc = open_service(d.path());
        opened(&svc, &root).await;
        for (epoch, text) in [(1, "one\n"), (2, "one\ntwo\n")] {
            let tree = Sessions::new(svc.clone(), alive())
                .of_tree(&root)
                .expect("a checkout");
            let c = Cause {
                session: Some("a1".into()),
                step: Some(epoch.to_string()),
                ..Cause::default()
            };
            tree.on_agent_write("a.txt", text.as_bytes(), "a1", c, f64::from(epoch))
                .unwrap();
        }
        let s = svc.stream_for(None, "main").await.unwrap();
        let evs = events_of(&svc, s).await;
        let writers: std::collections::BTreeSet<_> = evs.iter().map(|e| e.id.writer).collect();
        assert!(evs.len() >= 3, "{evs:?}");
        assert_eq!(writers.len(), 1, "one writer for the whole session");
        let who = *writers.iter().next().unwrap();
        let spec = svc
            .call(move |b, st| st.writer_of(who))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((spec.kind, spec.name.as_str()), (WriterKind::Agent, "a1"));
    })
}

/// A session whose `Life` is `Ended` writes nothing: the write and the claim are refused, and no event is added.
#[test]
fn an_ended_sessions_write_is_refused() {
    run(async {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("work");
        std::fs::create_dir_all(&root).unwrap();
        let svc = open_service(d.path());
        opened(&svc, &root).await;
        let ended: Ended = Arc::new(|sid| sid == "a1");
        let tree = Sessions::new(svc.clone(), ended)
            .of_tree(&root)
            .expect("a checkout");
        let r = tree.on_agent_write("a.txt", b"one\n", "a1", cause("1"), 1.0);
        assert!(r.is_err(), "an ended session may not write");
        let e = r.unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
        eitri::fs::write_async(root.join("b.txt"), "x\n")
            .await
            .unwrap();
        let e = tree
            .claim(&["b.txt".to_string()], false, "a1", cause("2"), 2.0)
            .unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Refused, "{e}");
        let s = svc.stream_for(None, "main").await.unwrap();
        assert!(events_of(&svc, s).await.is_empty(), "no event");
        // another session still writes
        tree.on_agent_write("c.txt", b"y\n", "a2", Cause::default(), 3.0)
            .unwrap();
        assert!(!events_of(&svc, s).await.is_empty());
    })
}
