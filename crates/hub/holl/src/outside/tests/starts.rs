//! A plan run's worker while nobody can say if it may have its task: the look at the deny list has no answer. The start
//! waits for the runner's next step, before the worker is there and after, with no card and no kill.
//!
//! test-pattern: D (a real front in a temp folder and the mock agent, a real process; the look dies on the test's word, and
//! the test makes the runner's steps, so nothing waits for a time)

use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU8, Ordering};

use norn::deny::Step;
use norn::write::jobs::{NewJob, NewTask, job_create, job_set};
use runstav::methods::agents::{EntryType, SessionStatus};
use stjorn::host::Host;
use stjorn::runner::tick;
use tokio::sync::watch;
use urdr::graph::TxMeta;

use super::*;

const JOB: &str = "startjob";

/// No look has an answer.
const NEVER: u8 = 0;
/// A look has an answer until the worker's session is there.
const UNTIL_A_WORKER: u8 = 1;
const ALWAYS: u8 = 2;

/// The running job [`JOB`] with one ready task, whose plan is a file: the list is asked about it.
async fn job(b: &saman::Blocking, w: &World) {
    let mock = skuld::workspace_bin_built(b, "domr", "ratatoskr-mock", None);
    let settings = w.dir.path().join("config").join("settings.toml");
    let text = format!(
        "agents.profiles.mock-claude.command = [{mock:?}, \"acp\", \"--as\", \"claude\"]\n\
         agents.routes = {{ implement = \"mock-claude\" }}\n"
    );
    eitri::fs::write_async(&settings, text).await.unwrap();
    eitri::fs::set_permissions_async(&settings, std::fs::Permissions::from_mode(0o600))
        .await
        .unwrap();
    w.f.refresh_settings().await;
    let plan = w.root.join("plan.md");
    let text = "# Plan\n\n### Task 1: Add the note\n\n**Role:** implement\n\nAdd note.txt.\n";
    eitri::fs::write_async(&plan, text).await.unwrap();
    let new = NewJob {
        id: JOB.into(),
        title: "Plan".into(),
        plan: Some(plan.to_string_lossy().into_owned()),
        repo: Some(w.root.to_string_lossy().into_owned()),
        tasks: vec![NewTask {
            n: 1,
            title: "Add the note".into(),
            role: Some("implement".into()),
            deps: Vec::new(),
        }],
        data: None,
    };
    w.f.writer
        .db
        .write(
            TxMeta::new("user", urdr::graph::Class::User, "starts"),
            move |tx| {
                job_create(tx, new, 1.0)?;
                job_set(tx, JOB, Some("running"), None, 2.0)
            },
        )
        .await
        .unwrap();
}

/// The titles of the cards of the job.
async fn cards(w: &World) -> Vec<String> {
    w.f.writer
        .db
        .read(|c| {
            let mut all = c.prepare("select title from card where job = ?1")?;
            let titles = all.query_map([JOB], |r| r.get(0))?;
            Ok(titles.collect::<Result<Vec<String>, _>>()?)
        })
        .await
        .unwrap()
}

/// The runner makes a step and the start asks again: it waits for an answer. A start that ended asks no more, and the
/// test says so here.
async fn asks_again(host: &Arc<dyn Host>, deaths: &mut watch::Receiver<u32>) {
    let before = *deaths.borrow_and_update();
    let runs = host.runs();
    runs.stepped();
    tokio::select! {
        biased;
        () = runs.settled(JOB) => panic!("the start ended: it does not wait for an answer"),
        more = deaths.wait_for(|n| *n > before) => { more.unwrap(); }
    }
}

/// Fault: `tick::start` that ends the worker, or makes the card, for `Asked::NotNow` as for `Asked::No`.
#[test]
fn a_start_that_cannot_be_judged_now_waits_and_its_worker_lives() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            job(b, &w).await;
            let host: Arc<dyn Host> = w.f.clone();
            let (died, mut deaths) = watch::channel(0u32);
            let answers = Arc::new(AtomicU8::new(NEVER));
            let (when, front) = (answers.clone(), Arc::downgrade(&host));
            let graph = w.f.tools().graph().expect("the graph store");
            graph.deny.at_each_step(move |_, step| {
                if step != Step::Stamps {
                    return;
                }
                let dies = match when.load(Ordering::SeqCst) {
                    NEVER => true,
                    UNTIL_A_WORKER => front
                        .upgrade()
                        .is_some_and(|f| !f.agents().snapshots().is_empty()),
                    _ => false,
                };
                if dies {
                    died.send_modify(|n| *n += 1);
                }
                assert!(!dies, "the look dies");
            });

            // nobody can say: no worker starts, and no card says that it may not
            tick::step(&host, JOB).await.unwrap();
            deaths.wait_for(|n| *n > 0).await.unwrap();
            assert!(host.agents().snapshots().is_empty(), "a worker started");
            assert_eq!(cards(&w).await, Vec::<String>::new());
            asks_again(&host, &mut deaths).await;

            // it goes on at the next step; now nobody can say it of the worker's prompt
            answers.store(UNTIL_A_WORKER, Ordering::SeqCst);
            asks_again(&host, &mut deaths).await;
            // the worker is there, and its start still waits
            asks_again(&host, &mut deaths).await;
            assert_eq!(cards(&w).await, Vec::<String>::new());

            answers.store(ALWAYS, Ordering::SeqCst);
            host.runs().stepped();
            host.runs().settled(JOB).await;
            assert_eq!(cards(&w).await, Vec::<String>::new());
            its_one_worker_has_its_prompt(&host).await;
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The job has one worker, which lives and gets its task's prompt.
async fn its_one_worker_has_its_prompt(host: &Arc<dyn Host>) {
    let all = host.agents().snapshots();
    let [worker] = all.as_slice() else {
        panic!("one worker: {all:?}");
    };
    assert_ne!(worker.status, Some(SessionStatus::Exited));
    // the prompt can wait in the session's queue until the agent has said hello
    let mut changes = host.agents().changes();
    loop {
        let said = host.agents().get(&worker.id).unwrap();
        let given = said.entries.iter().any(|e| {
            e.kind == EntryType::User && json!(e).to_string().contains("[drgnx task startjob#1]")
        });
        if given {
            return;
        }
        stund::real::timeout(std::time::Duration::from_secs(60), changes.changed())
            .await
            .expect("the worker has its prompt")
            .unwrap();
    }
}

/// The user's list changes again and again while the brief of a worker that is there is made. The worker lives, and it has
/// its prompt as soon as the list holds still, by the list's word alone: the runner makes no step here.
///
/// Fault: a brief under a list that moved is `Asked::No`, so the start ends the worker and makes a card.
#[test]
fn a_list_that_moves_while_a_workers_brief_is_made_ends_no_worker() {
    /// More looks than one check of the task and one brief take.
    const MOVES: u8 = 12;
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            job(b, &w).await;
            let host: Arc<dyn Host> = w.f.clone();
            let file = w.dir.path().join("config").join(norn::deny::DENY_FILE);
            let (front, moves) = (Arc::downgrade(&host), Arc::new(AtomicU8::new(0)));
            let moved = moves.clone();
            let graph = w.f.tools().graph().expect("the graph store");
            graph.deny.at_each_step(move |b, step| {
                let there = || {
                    front
                        .upgrade()
                        .is_some_and(|f| !f.agents().snapshots().is_empty())
                };
                if step != Step::Stamps || moved.load(Ordering::SeqCst) == MOVES || !there() {
                    return;
                }
                let n = moved.fetch_add(1, Ordering::SeqCst);
                let entry = json!({"kind": "folder", "path": format!("/nowhere-{n}")});
                let list = json!({"version": 1, "entries": [entry]}).to_string();
                eitri::replace_file(b, &file, list.as_bytes()).unwrap();
            });

            tick::step(&host, JOB).await.unwrap();
            // the bound is only for the red
            let settled = host.runs().settled(JOB);
            stund::real::timeout(std::time::Duration::from_secs(60), settled)
                .await
                .expect("the word of the list wakes the start");
            assert_eq!(moves.load(Ordering::SeqCst), MOVES, "the list moved");
            assert_eq!(cards(&w).await, Vec::<String>::new());
            its_one_worker_has_its_prompt(&host).await;
            w.f.end_now().await;
        })
    })
    .unwrap();
}
