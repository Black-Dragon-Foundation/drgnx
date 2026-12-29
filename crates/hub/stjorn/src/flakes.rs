//! The flake register's doors and feeds (work tracking §5.6; `docs/develop/coordination.md`, "Flakes"):
//! - `flakes/list`, `flakes/write` (own, fixed): the user's doors to `norn::write::flakes`;
//! - [`on_evidence`]: a run's rows, once recorded: each failing test row in a package or case the run's branch did not
//!   touch (its lane's diff against its base) is a flake, and each passing row counts toward a fixed flake's proof
//!   (`work.flake-proof-runs`);
//! - [`on_hold`]: the rows a gate holds as flaky (`vordr::gates::flake_holds`) open flakes too.

use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
use crate::records::git_out;
use norn::lifecycle::flake::State as FlakeState;
use norn::store::CoordDb;
use norn::write::flakes::{self, Flake};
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
    let commit = f.state.commit().map(str::to_owned);
    let reason = match &f.state {
        FlakeState::WontFix { why } => Some(why.as_str().to_owned()),
        _ => None,
    };
    FlakeRow {
        reason,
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
                    FlakeWrite::Wontfix { test, reason } => flakes::wontfix(tx, &test, &reason)?,
                })
            },
        )
        .await
        .map_err(|e| match e {
            norn::store::CoordError::Refused(message)
            | norn::store::CoordError::Missing(message)
            | norn::store::CoordError::Conflict(message) => {
                Error::new(runstav::wire::ErrorCode::NotAllowed, message)
            }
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
/// passing rows count toward their fixed flakes' proof when the lane's worktree has the fix commit (as many green runs as
/// `work.flake-proof-runs` of the lane's project says in SETTINGS).  A task with no lane has no branch to judge by: its
/// failures open nothing and its passes prove nothing; a git that cannot say is no verdict either way.  When the
/// project's settings cannot be read, the failures are kept, no pass counts, and the error is the answer.
pub async fn on_evidence(
    db: &CoordDb,
    e: &Evidence,
    settings: &std::sync::Arc<hattr::Settings>,
) -> villa::Result<()> {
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
    let (lane, fixes) = db
        .read(move |c| {
            let lane = norn::write::lanes::list(c, None)?
                .into_iter()
                .find(|l| l.current.as_deref() == Some(task.as_str()));
            // the fix commits of the fixed flakes of the passing rows
            let fixes: Vec<(String, String)> = flakes::list(c)?
                .into_iter()
                .filter_map(|f| match &f.state {
                    FlakeState::Fixed { commit, .. } if passed.contains(&f.test) => {
                        Some((f.test.clone(), commit.clone()))
                    }
                    _ => None,
                })
                .collect();
            Ok((lane, fixes))
        })
        .await
        .map_err(internal)?;
    let Some(l) = lane else {
        return Ok(());
    };
    let proof_runs = if fixes.is_empty() {
        // no fixed flake passed: nothing counts, so nothing is asked
        Ok(0)
    } else {
        settings
            .flake_proof_runs_in(std::path::Path::new(&l.worktree))
            .await
    };
    let counted = proof_runs.as_ref().ok().copied();
    let want_changed = !failed.is_empty();
    let (changed, has_fix) = crate::clock::blocking(move |b| {
        let wt = std::path::Path::new(&l.worktree);
        let changed = want_changed
            .then(|| crate::lanes::changed(b, wt, &l.base, &l.branch))
            .flatten();
        let has_fix: Vec<(String, Option<bool>)> = fixes
            .into_iter()
            .map(|(test, commit)| {
                let known =
                    git_out(b, wt, &["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_some();
                let has = known.then(|| {
                    git_out(b, wt, &["merge-base", "--is-ancestor", &commit, "HEAD"]).is_some()
                });
                (test, has)
            })
            .collect();
        (changed, has_fix)
    })
    .await
    .map_err(|e| villa::Error::internal(format!("git: {e}")))?;
    let run = e.job.clone();
    db.write(hub(), move |tx| {
        if !failed.is_empty() {
            flakes::from_run(tx, &run, &failed, changed.as_deref())?;
        }
        if let Some(proof_runs) = counted {
            for (t, has) in &has_fix {
                flakes::passed(tx, t, &run, *has, proof_runs)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(internal)?;
    proof_runs.map(|_| ())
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

#[cfg(test)]
mod tests;
