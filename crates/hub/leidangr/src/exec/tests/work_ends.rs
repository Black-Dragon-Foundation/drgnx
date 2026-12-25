//! The end of a job reaches the job's record in the work graph once, also when the first call gets no answer: it stays
//! in the job store's outbox until it is answered.

use super::*;
use crate::exec::Work;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// How long a wait of these rows may take before it is called failed; each waits for an event.
const HANG: Duration = Duration::from_secs(20);

/// A work graph that answers, or does not.
#[derive(Default)]
struct Graph {
    down: AtomicBool,
    /// What it says while it is down: its store failed, in place of no answer.
    store: AtomicBool,
    started: AtomicUsize,
    taken: Mutex<Vec<(String, String)>>,
    heard: tokio::sync::Notify,
}

impl Graph {
    fn taken(&self) -> Vec<(String, String)> {
        let mut taken = saman::lock(&self.taken).clone();
        taken.sort();
        taken
    }

    async fn heard(&self) {
        stund::real::timeout(HANG, self.heard.notified())
            .await
            .expect("an end was told");
    }
}

impl Work for Graph {
    fn started(&self, _new: norn::write::exec::ExecNew) -> Boxed<'_, villa::Result<String>> {
        let n = self.started.fetch_add(1, Ordering::SeqCst) + 1;
        Box::pin(async move { Ok(format!("e{n}")) })
    }

    fn ended(
        &self,
        entity: String,
        end: norn::write::exec::ExecEnd,
    ) -> Boxed<'_, villa::Result<()>> {
        Box::pin(async move {
            let down = self.down.load(Ordering::SeqCst);
            if !down {
                saman::lock(&self.taken).push((entity, end.status));
            }
            self.heard.notify_one();
            if down && self.store.load(Ordering::SeqCst) {
                Err(villa::Error::internal("the store failed"))
            } else if down {
                Err(villa::Error::unavailable("no answer"))
            } else {
                Ok(())
            }
        })
    }
}

fn with(graph: &Arc<Graph>) -> Hooks {
    Hooks {
        work: Some(graph.clone()),
        ..hooks()
    }
}

async fn start(r: &Runner, cwd: &Path) -> String {
    r.start(spec(Starter::User, cwd, "true", Duration::from_secs(60)))
        .await
        .unwrap()
}

/// Waits until no end is left to tell.
async fn all_told(r: &Runner) {
    stund::real::timeout(HANG, async {
        while !r.queue().unwrap().work_ends().await.unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("each end was answered");
}

/// An end that got no answer is kept, and the next hub tells it.
#[test]
fn an_end_with_no_answer_is_told_again_at_the_next_start() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let silent = Arc::new(Graph::default());
        silent.down.store(true, Ordering::SeqCst);
        let first = tokio::runtime::Runtime::new().unwrap();
        let (last, id) = first.block_on(async {
            let r = open_with(b, d.path(), with(&silent));
            let id = start(&r, d.path()).await;
            silent.heard().await;
            assert_eq!(
                r.queue().unwrap().work_ends().await.unwrap(),
                std::slice::from_ref(&id)
            );
            (r, id)
        });
        last.shutdown_queue(b);
        drop(last);
        first.shutdown_background();
        let second = tokio::runtime::Runtime::new().unwrap();
        second.block_on(async {
            let graph = Arc::new(Graph::default());
            let r = open_with(b, d.path(), with(&graph));
            graph.heard().await;
            assert_eq!(
                graph.taken(),
                [("e1".to_string(), "done".to_string())],
                "{id}"
            );
            all_told(&r).await;
        });
    })
    .unwrap();
}

/// An end that got no answer is told again after the next end that is answered, with no restart.
#[test]
fn an_end_with_no_answer_is_told_again_after_one_that_is_answered() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let graph = Arc::new(Graph::default());
        graph.down.store(true, Ordering::SeqCst);
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), with(&graph));
            start(&r, d.path()).await;
            graph.heard().await;
            graph.down.store(false, Ordering::SeqCst);
            start(&r, d.path()).await;
            stund::real::timeout(HANG, async {
                while graph.taken().len() < 2 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("both ends");
            assert_eq!(
                graph.taken(),
                [
                    ("e1".to_string(), "done".to_string()),
                    ("e2".to_string(), "done".to_string())
                ]
            );
            all_told(&r).await;
        });
    })
    .unwrap();
}

/// A store that failed is no refusal: the end stays to be told, as one that got no answer.
#[test]
fn an_end_that_the_graphs_store_failed_is_kept() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let graph = Arc::new(Graph::default());
        graph.down.store(true, Ordering::SeqCst);
        graph.store.store(true, Ordering::SeqCst);
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), with(&graph));
            let mut ends = r.subscribe();
            let id = start(&r, d.path()).await;
            // the end goes to the events after it was told to the graph
            stund::real::timeout(HANG, async {
                while !matches!(ends.recv().await, Ok(JobEvent::Done(_))) {}
            })
            .await
            .expect("the job ended");
            assert_eq!(
                r.queue().unwrap().work_ends().await.unwrap(),
                std::slice::from_ref(&id)
            );
        });
    })
    .unwrap();
}
