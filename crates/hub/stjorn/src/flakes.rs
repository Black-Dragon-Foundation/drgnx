//! The flake register's doors and feeds (work tracking §5.6; `docs/develop/coordination.md`, "Flakes"):
//! - `flakes/list`, `flakes/write` (own, fixed): the user's doors to `norn::write::flakes`;
//! - [`on_evidence`]: a run's rows, once recorded: each failing test row in a package or case the run's branch did not
//!   touch (its lane's diff against its base) is a flake, and each passing row counts toward a fixed flake's proof
//!   (`work.flake-proof-runs`);
//! - [`on_hold`]: the rows a gate holds as flaky (`vordr::gates::flake_holds`) open flakes too.

use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
use norn::store::CoordDb;
use norn::write::flakes::{self, Flake, FlakeState};
use runstav::methods::Empty;
use runstav::methods::lanes::{FlakeRow, FlakeWrite, FlakeWritten, Flakes};
use runstav::wire::Error;
use urdr::graph::{Class, TxMeta};
use vordr::evidence::Evidence;
use vordr::rows::{Class as RowClass, Verdict};

fn hub() -> TxMeta {
    TxMeta::new("hub", Class::System, "flakes")
}

/// F as the wire's row.
pub fn row(f: Flake) -> FlakeRow {
    let commit = match &f.state {
        FlakeState::Fixed { commit } => Some(commit.clone()),
        _ => None,
    };
    FlakeRow {
        state: f.state.word().to_owned(),
        id: f.id,
        test: f.test,
        first_run: f.first_run,
        last_run: f.last_run,
        count: f.count,
        owner: f.owner,
        commit,
        greens: f.greens,
    }
}

/// `flakes/list`.
pub async fn list(f: &dyn Host, _: &Caller, _: Empty) -> Result<Flakes, Error> {
    let all = f
        .writer()
        .db
        .read(|c| Ok(flakes::list(c)?))
        .await
        .map_err(fail)?;
    Ok(Flakes {
        flakes: all.into_iter().map(row).collect(),
    })
}

/// `flakes/write`, as the user.
pub async fn write(f: &dyn Host, _: &Caller, p: FlakeWrite) -> Result<FlakeWritten, Error> {
    let id = f
        .writer()
        .db
        .write(
            TxMeta::new("user", Class::User, "flakes/write"),
            move |tx| {
                Ok(match p {
                    FlakeWrite::Own { test, owner } => flakes::own(tx, &test, &owner)?,
                    FlakeWrite::Fixed { test, commit } => flakes::fixed(tx, &test, &commit)?,
                })
            },
        )
        .await
        .map_err(|e| match e {
            norn::store::CoordError::Refused(message) => Error {
                code: runstav::wire::ErrorCode::NotAllowed,
                message,
                path: None,
            },
            e => fail(e),
        })?;
    Ok(FlakeWritten { id })
}

/// A failing row that can be a flake: a test's own failure (an assertion, an error, a timeout), never a build, the
/// machine's, or the row that stands for the job.
fn flaky_kind(r: &vordr::rows::Row) -> bool {
    r.verdict == Verdict::Fail
        && r.name != vordr::rows::JOB_ROW
        && !matches!(r.class, Some(RowClass::Build | RowClass::Infra))
}

/// The run E (its job) of a task, recorded: its failing rows where its lane's branch touched nothing are flakes, and its
/// passing rows count toward their fixed flakes' proof (PROOF_RUNS green runs).  A task with no lane has no branch to
/// judge "touched" by: its failures open nothing.
pub async fn on_evidence(db: &CoordDb, e: &Evidence, proof_runs: u32) -> villa::Result<()> {
    let internal = |e: norn::store::CoordError| villa::Error::internal(e.to_string());
    let failed: Vec<String> = e
        .rows
        .iter()
        .filter(|r| flaky_kind(r))
        .map(|r| r.name.clone())
        .collect();
    let passed: Vec<String> = e
        .rows
        .iter()
        .filter(|r| r.verdict == Verdict::Pass)
        .map(|r| r.name.clone())
        .collect();
    let task = e.task.clone();
    let lane = db
        .read(move |c| {
            Ok(norn::write::lanes::list(c, None)?
                .into_iter()
                .find(|l| l.current.as_deref() == Some(task.as_str())))
        })
        .await
        .map_err(internal)?;
    let changed = match (lane, failed.is_empty()) {
        (Some(l), false) => Some(
            crate::clock::blocking(move || {
                crate::lanes::changed(std::path::Path::new(&l.worktree), &l.base, &l.branch)
                    .unwrap_or_default()
            })
            .await
            .map_err(|e| villa::Error::internal(format!("git: {e}")))?,
        ),
        _ => None,
    };
    let run = e.job.clone();
    db.write(hub(), move |tx| {
        if let Some(changed) = &changed {
            flakes::from_run(tx, &run, &failed, changed)?;
        }
        for t in &passed {
            flakes::passed(tx, t, &run, proof_runs)?;
        }
        Ok(())
    })
    .await
    .map_err(internal)
}

/// The rows ROWS a gate held as flaky in the run RUN: each one a flake.
pub async fn on_hold(db: &CoordDb, rows: &[String], run: &str) -> villa::Result<()> {
    let (rows, run) = (rows.to_vec(), run.to_owned());
    db.write(hub(), move |tx| {
        for r in &rows {
            flakes::failed(tx, r, &run)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| villa::Error::internal(e.to_string()))
}
