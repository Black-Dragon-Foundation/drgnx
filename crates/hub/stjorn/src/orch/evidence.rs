//! Evidence (`docs/develop/orchestration.md`, "Evidence"): every job a task's session ran is recorded as that task's
//! `red` or `green` evidence once it ends, on the job's facts; `orch/evidence` reads a task's records.

use crate::dispatch::Caller;
use crate::exec::{JobEvent, Runner};
use crate::host::Host;
use runstav::methods::orch::{ByTask, EvidenceList};
use runstav::wire::{Error, ErrorCode};
use std::sync::Arc;
use vordr::evidence::Evidence;
use vordr::rows::Verdict;

// a job's evidence is read from the runner alone, in `leidangr`
pub use crate::exec::ends::{no_evidence, of_job};

/// Record E in the graph; its rows then feed the flake register (`crate::flakes::on_evidence`).
pub async fn record(front: &dyn Host, e: Evidence) -> Result<(), Error> {
    let tx = urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "orch/evidence");
    let rows = e.clone();
    front
        .writer()
        .db
        .write(tx, move |tx| norn::write::evidence::record(tx, &e, None))
        .await
        .map_err(crate::coord::fail)?;
    let proof_runs = front.settings().values_for(None).work_flake_proof_runs;
    // the evidence is kept whatever the register makes of it
    if let Err(err) = crate::flakes::on_evidence(&front.writer().db, &rows, proof_runs).await {
        tracing::warn!("the flake register: {err}");
    }
    Ok(())
}

/// The task a session works on, as the agents' snapshots say.
fn task_of(front: &dyn Host, session: &str) -> Option<String> {
    front
        .agents()
        .snapshots()
        .into_iter()
        .find(|s| s.id == session)
        .and_then(|s| s.task)
}

/// Every job that ends whose session works on a task, or that a gate started for one, is that task's evidence (a hub
/// task of its own; it ends with the runner's events).  Each end, once taken, is settled with the runner: until then
/// the job is busy in its tree, so a gate never judges between a run's end and its evidence.
pub async fn run(front: Arc<dyn Host>, mut rx: tokio::sync::broadcast::Receiver<JobEvent>) {
    loop {
        let done = match rx.recv().await {
            Ok(JobEvent::Done(d)) => d,
            Ok(_) => continue,
            // events were dropped: the gates' runs whose jobs ended meanwhile are settled now (a session's own job
            // missed here is no one's evidence; its next run is)
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!("the evidence watcher missed {n} job events");
                let done = crate::orch::gates::ended_ids(front.as_ref()).await;
                for (id, run) in front.orch().take_ended(|id| done.contains(id)) {
                    settle(&front, &id, run).await;
                }
                front.exec().settled_all();
                continue;
            }
            Err(_) => return,
        };
        take(&front, &done).await;
        front.exec().settled(&done.id);
    }
}

/// Job DONE's end: a gate's run settled, a task's session's run recorded.
async fn take(front: &dyn Host, done: &runstav::methods::exec::ExecDone) {
    // a run a gate started is its task's
    if let Some(run) = front.orch().take(&done.id) {
        settle(front, &done.id, run).await;
        return;
    }
    let Some(task) = done.session.as_deref().and_then(|s| task_of(front, s)) else {
        return;
    };
    if let Some(e) = of_job(front.exec(), &done.id, &task).await
        && let Err(err) = record(front, e).await
    {
        tracing::warn!("job {}: evidence not recorded: {}", done.id, err.message);
    }
}

/// Gate run ID whose tree moved while it ran, as TASK's run without a test result (`error`, so the gate holds at once
/// rather than starting it again: the same command moves the same tree), on the facts it had at submit, its note
/// naming the files that changed.  None for a run whose tree stayed.
pub async fn moved_run(runner: &Runner, id: &str, task: &str) -> Option<Evidence> {
    let (files, facts) = runner.moved(id).await?;
    Some(Evidence {
        kind: "red".into(),
        task: task.to_string(),
        job: id.to_string(),
        facts,
        rows: vec![vordr::rows::Row {
            name: vordr::rows::JOB_ROW.into(),
            verdict: Verdict::Fail,
            class: Some(vordr::rows::Class::Error),
            symbols: Vec::new(),
        }],
        truncated: false,
        at: crate::clock::wall_secs(),
        note: Some(crate::exec::moved_line(&files)),
    })
}

/// Gate run RUN (job ID) ended: its evidence for its task (or, when its tree moved, the run that holds the gate), then
/// its detached worktree goes.
pub async fn settle(front: &dyn Host, id: &str, run: crate::orch::gates::Run) {
    let found = match of_job(front.exec(), id, &run.task).await {
        Some(e) => Some(e),
        None => moved_run(front.exec(), id, &run.task).await,
    };
    match found {
        Some(e) => {
            let kind = e.kind.clone();
            match record(front, e).await {
                Ok(()) => tracing::info!(task = run.task, job = id, "the gate's run ended: {kind}"),
                Err(err) => tracing::warn!("job {id}: evidence not recorded: {}", err.message),
            }
        }
        None => {
            let why = no_evidence(front.exec(), id).await;
            tracing::warn!(
                task = run.task,
                job = id,
                "the gate's run ended with no evidence: {why}"
            );
        }
    }
    annall::done(
        crate::clock::blocking(move |b| crate::orch::gates::cleanup(b, &run)).await,
        "crate::clock::blocking",
    );
}

/// `orch/evidence`: a task's evidence, oldest first.
pub async fn list(front: &dyn Host, _: &Caller, p: ByTask) -> Result<EvidenceList, Error> {
    let task = p.task.as_str().to_owned();
    let found = front
        .writer()
        .db
        .read(move |c| norn::read::evidence::of_task(c, &task))
        .await
        .map_err(crate::coord::fail)?;
    let evidence = found
        .into_iter()
        .map(|e| {
            serde_json::to_value(e).map_err(|err| Error {
                code: ErrorCode::Internal,
                message: err.to_string(),
                path: None,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(EvidenceList { evidence })
}
