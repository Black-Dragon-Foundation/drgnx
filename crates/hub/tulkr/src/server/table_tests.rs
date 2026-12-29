//! The owners over a world whose servers are in this process: in-memory pipes, and a clock that is paused.

use super::actor::{Boxed, Control, ProcessEvent, Running, World};
use super::state::{Event, Off, Phase, Refusal, Settings};
use super::table::{Place, ServerAt, Table};
use crate::client::{Limits, MAX_FRAME, Owner, read_frame};
use crate::ready::Rule;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::sync::mpsc;

/// What the next facts and starts are.
#[derive(Default)]
struct Fake {
    refusal: Mutex<Option<Refusal>>,
    no_program: Mutex<bool>,
    starts: AtomicUsize,
    /// What the server processes heard, by their number of start.
    heard: Arc<Mutex<Vec<String>>>,
}

struct Kill(mpsc::UnboundedSender<ProcessEvent>);

impl Drop for Kill {
    fn drop(&mut self) {
        self.kill();
    }
}

impl Control for Kill {
    fn kill(&self) {
        // the watch of a process that is gone takes nothing
        drop(self.0.send(ProcessEvent::Exited {
            log: "killed".into(),
            killed_for_memory: None,
        }));
    }
}

/// A server that answers every request with null and exits on `exit`.
async fn serve(
    input: DuplexStream,
    mut output: DuplexStream,
    events: mpsc::UnboundedSender<ProcessEvent>,
    heard: Arc<Mutex<Vec<String>>>,
) {
    let mut input = BufReader::new(input);
    while let Ok(Some(message)) = read_frame(&mut input, MAX_FRAME).await {
        let method = message["method"].as_str().unwrap_or_default().to_string();
        saman::lock(&heard).push(method.clone());
        if method == "exit" {
            break;
        }
        if let Some(id) = message.get("id") {
            let body = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "result": null}))
                .expect("a message");
            let mut frame = vor::frame::head(body.len(), &[]);
            frame.extend(body);
            if output.write_all(&frame).await.is_err() {
                break;
            }
        }
    }
    drop(events.send(ProcessEvent::Exited {
        log: String::new(),
        killed_for_memory: None,
    }));
}

impl World for Fake {
    fn refusal<'a>(&'a self, _key: &'a ServerAt) -> Boxed<'a, Option<Refusal>> {
        Box::pin(async move { saman::lock(&self.refusal).clone() })
    }

    fn settings(&self) -> Settings {
        Settings {
            idle_ms: 600_000,
            restarts: 2,
            window_ms: 600_000,
            stop_deadline_ms: 5_000,
        }
    }

    fn start<'a>(&'a self, _key: &'a ServerAt) -> Boxed<'a, Result<Running, Refusal>> {
        Box::pin(async move {
            if *saman::lock(&self.no_program) {
                return Err(Refusal::Failed {
                    why: "no such program".into(),
                });
            }
            self.starts.fetch_add(1, Ordering::SeqCst);
            let (writer, input) = duplex(64 * 1024);
            let (output, reader) = duplex(64 * 1024);
            let (events, watch) = mpsc::unbounded_channel();
            crate::clock::spawn(
                "test:server",
                serve(input, output, events.clone(), self.heard.clone()),
            );
            Ok(Running {
                reader: Box::new(reader),
                writer: Box::new(writer),
                owner: Owner {
                    rule: Rule::Initialized,
                    settings: Box::new(|_, _| Value::Null),
                    limits: Limits::default(),
                },
                initialize: json!({}),
                control: Box::new(Kill(events)),
                events: watch,
            })
        })
    }
}

fn key(root: &str) -> ServerAt {
    ServerAt {
        root: root.into(),
        server: "a-server".into(),
        place: Place::Here,
    }
}

fn table() -> (Arc<Fake>, Table<Fake>) {
    let world = Arc::new(Fake::default());
    (world.clone(), Table::new(world))
}

const LONG: Duration = Duration::from_secs(30);

#[test]
fn ten_questions_at_once_start_one_server() {
    saman::block_on_paused(async {
        let (world, table) = table();
        let owner = table.owner(&key("/w/one"));
        let asked: Vec<_> = (0..10)
            .map(|_| {
                let owner = owner.clone();
                crate::clock::spawn("test:question", async move { owner.question().await })
            })
            .collect();
        for answer in asked {
            assert!(answer.await.unwrap().is_some());
        }
        assert!(matches!(
            owner.ready(LONG).await,
            Some(Ok(Phase::Ready { .. }))
        ));
        assert_eq!(world.starts.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn two_projects_and_two_worktrees_have_their_own_servers() {
    saman::block_on_paused(async {
        let (world, table) = table();
        for root in ["/a/repo", "/a/repo/.worktrees/x", "/b/repo"] {
            table.owner(&key(root)).ready(LONG).await;
        }
        assert_eq!(world.starts.load(Ordering::SeqCst), 3);
        assert_eq!(table.all().len(), 3);
    });
}

#[test]
fn no_server_starts_where_the_facts_refuse_it_and_it_starts_when_they_change() {
    saman::block_on_paused(async {
        let (world, table) = table();
        *saman::lock(&world.refusal) = Some(Refusal::NotAllowedHere);
        let owner = table.owner(&key("/w"));
        assert_eq!(
            owner.ready(LONG).await,
            Some(Ok(Phase::Refused(Refusal::NotAllowedHere)))
        );
        assert_eq!(world.starts.load(Ordering::SeqCst), 0);
        *saman::lock(&world.refusal) = None;
        table.facts_changed().await;
        let mut phase = owner.watch();
        phase
            .wait_for(|p| matches!(p, Phase::Ready { .. }))
            .await
            .unwrap();
    });
}

#[test]
fn a_start_that_fails_is_refused_with_why() {
    saman::block_on_paused(async {
        let (world, table) = table();
        *saman::lock(&world.no_program) = true;
        let phase = table.owner(&key("/w")).ready(LONG).await;
        assert_eq!(
            phase,
            Some(Ok(Phase::Refused(Refusal::Failed {
                why: "no such program".into()
            })))
        );
    });
}

#[test]
fn an_idle_server_is_asked_to_end_and_a_question_starts_it_again() {
    saman::block_on_paused(async {
        let (world, table) = table();
        let owner = table.owner(&key("/w"));
        owner.ready(LONG).await;
        let mut phase = owner.watch();
        // the paused clock jumps to the idle timer
        phase
            .wait_for(|p| *p == Phase::Off(Off::Idle))
            .await
            .unwrap();
        let heard = saman::lock(&world.heard).clone();
        assert!(
            heard.ends_with(&["shutdown".into(), "exit".into()]),
            "{heard:?}"
        );
        owner.ready(LONG).await;
        assert_eq!(world.starts.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn a_stop_by_the_user_ends_the_process() {
    saman::block_on_paused(async {
        let (_, table) = table();
        let owner = table.owner(&key("/w"));
        owner.ready(LONG).await;
        owner.tell(Event::UserStop);
        let mut phase = owner.watch();
        phase
            .wait_for(|p| *p == Phase::Off(Off::User))
            .await
            .unwrap();
    });
}
