//! The flake register (work tracking §5.6; `docs/develop/coordination.md`, "Flakes"): the doors to a flake's lifecycle
//! ([`crate::lifecycle::flake`], its one writer). One `flake` entity per test that failed where nothing touched it,
//! `flake:<12 hex>` (a hash of the test's row name), `status` its state's word and `data {test, first_run, last_run,
//! count, state}`.
//! - a failing row of a run whose branch did not touch its package or case opens one, or counts again
//!   ([`from_run`]); a gate's `flaky` hold (a row that failed, then passed on the same tree) opens one too; a run
//!   whose touched paths git could not read opens nothing;
//! - `open → owned → fixed { commit } → proved`: a fixed flake is proved by `work.flake-proof-runs` green runs whose
//!   tree has the fix commit; a failure after the fix sends it back to its owner; `wontfix` ends it with a reason.

use urdr::Connection;
use urdr::graph::entity::{self, Ent};
use urdr::graph::{Tx, WriteError};

use crate::lifecycle::flake::{self, Event, State, Touch};
use crate::lifecycle::{Corrupt, Reason};

/// One flake, as the register lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Flake {
    pub id: String,
    pub test: String,
    pub first_run: String,
    pub last_run: String,
    pub count: u32,
    /// Its owner, or who fixed it.
    pub owner: Option<String>,
    pub state: State,
    /// Green runs with the fix since it was fixed (or that proved it).
    pub greens: u32,
}

impl Flake {
    /// The flake as the tools answer it: its fields, `state` its word, the fix `commit` and a won't-fix `reason`.
    pub fn to_json(&self) -> serde_json::Value {
        let reason = match &self.state {
            State::WontFix { why } => Some(why.as_str()),
            _ => None,
        };
        serde_json::json!({
            "id": self.id, "test": self.test, "first_run": self.first_run, "last_run": self.last_run,
            "count": self.count, "owner": self.owner, "state": self.state.word(), "commit": self.state.commit(),
            "greens": self.greens, "reason": reason,
        })
    }
}

/// The flake of the row TEST's id.
pub fn flake_id(test: &str) -> String {
    use sha1::{Digest, Sha1};
    let hex: String = Sha1::digest(test)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("flake:{hex}")
}

/// E as a flake; [`Corrupt`] when its state cannot be read.
pub fn of(e: &Ent) -> Result<Flake, Corrupt> {
    let d = &e.data;
    let s = |k: &str| d[k].as_str().unwrap_or("").to_owned();
    let state = flake::of(&e.id, e.status.as_deref().unwrap_or(""), d)?;
    let greens = match &state {
        State::Fixed { runs, .. } | State::Proved { runs, .. } => runs.len() as u32,
        _ => 0,
    };
    Ok(Flake {
        id: e.id.clone(),
        test: s("test"),
        first_run: s("first_run"),
        last_run: s("last_run"),
        count: d["count"].as_u64().unwrap_or(0) as u32,
        owner: state.owner().map(str::to_owned),
        state,
        greens,
    })
}

fn caller(tx: &Tx<'_>) -> crate::scope::Caller {
    crate::lifecycle::caller_of(tx)
}

fn missing(test: &str) -> WriteError {
    WriteError::Refused(format!("no flake for {test}"))
}

/// TEST failed in RUN where nothing touched it: a new flake, or one more count of the one there (a fixed one goes back
/// to its owner, a proved one opens again: the fix did not hold).  Its id.
pub fn failed(tx: &mut Tx<'_>, test: &str, run: &str) -> Result<String, WriteError> {
    let c = caller(tx);
    flake::transition(
        tx,
        test,
        Event::Failed {
            run: run.into(),
            touch: Touch::Untouched,
        },
        &c,
    )?;
    Ok(flake_id(test))
}

/// The flake of TEST is OWNER's to fix.
pub fn own(tx: &mut Tx<'_>, test: &str, owner: &str) -> Result<String, WriteError> {
    let c = caller(tx);
    flake::transition(tx, test, Event::Own { who: owner.into() }, &c)?
        .ok_or_else(|| missing(test))?;
    Ok(flake_id(test))
}

/// The flake of TEST was fixed at COMMIT: its proof runs start.
pub fn fixed(tx: &mut Tx<'_>, test: &str, commit: &str) -> Result<String, WriteError> {
    let c = caller(tx);
    flake::transition(
        tx,
        test,
        Event::Fixed {
            commit: commit.into(),
        },
        &c,
    )?
    .ok_or_else(|| missing(test))?;
    Ok(flake_id(test))
}

/// The flake of TEST will not be fixed, for REASON (never empty): it ends.
pub fn wontfix(tx: &mut Tx<'_>, test: &str, reason: &str) -> Result<String, WriteError> {
    let c = caller(tx);
    let why = Reason::new(reason)?;
    flake::transition(tx, test, Event::WontFix { why }, &c)?.ok_or_else(|| missing(test))?;
    Ok(flake_id(test))
}

/// TEST passed in RUN, whose tree has the fix commit when HAS_FIX says so (`None`: git could not say): a fixed flake
/// counts it, and is proved at PROOF_RUNS of them.  True when it is proved now. A test with no fixed flake is left.
pub fn passed(
    tx: &mut Tx<'_>,
    test: &str,
    run: &str,
    has_fix: Option<bool>,
    proof_runs: u32,
) -> Result<bool, WriteError> {
    if !matches!(flake::read(tx.sql(), test)?, Some(State::Fixed { .. })) {
        return Ok(false);
    }
    let c = caller(tx);
    let to = flake::transition(
        tx,
        test,
        Event::Passed {
            run: run.into(),
            has_fix,
            proof_runs,
        },
        &c,
    )?;
    Ok(matches!(to, Some(State::Proved { .. })))
}

/// The package a row's name starts with (`norn::tools::x`, `norn tools::x`), or none for a conformance case.
fn package_of(row: &str) -> Option<&str> {
    if !row.contains("::") && row.contains('/') {
        return None;
    }
    row.split([' ', ':']).next().filter(|p| !p.is_empty())
}

/// Whether the branch whose diff against its target is CHANGED touched the package or the conformance case of ROW.
pub fn touched(row: &str, changed: &[String]) -> bool {
    match package_of(row) {
        None => changed
            .iter()
            .any(|p| p == &format!("test/conformance/{row}.jsonl")),
        Some(pkg) => {
            let names = [pkg.to_owned(), pkg.replace('_', "-")];
            changed.iter().any(|p| {
                let parts: Vec<&str> = p.split('/').collect();
                // `crates/<area>/<pkg>/…`, or a top-level package (`xtask/…`, `app/…`)
                let at = match parts.as_slice() {
                    ["crates", _, name, _, ..] => Some(*name),
                    [name, _, ..] => Some(*name),
                    _ => None,
                };
                at.is_some_and(|n| names.iter().any(|x| x == n))
            })
        }
    }
}

/// RUN failed on the rows FAILED; its branch changed the paths CHANGED against its target (`None`: git could not say,
/// so no row is judged): each failing row whose package or case the branch did not touch is a flake.  The flakes it
/// opened or counted.
pub fn from_run(
    tx: &mut Tx<'_>,
    run: &str,
    failed_rows: &[String],
    changed: Option<&[String]>,
) -> Result<Vec<String>, WriteError> {
    let c = caller(tx);
    let mut out = Vec::new();
    for row in failed_rows {
        let touch = match changed {
            None => Touch::Unknown {
                why: "git could not say what the branch changed".into(),
            },
            Some(ch) if touched(row, ch) => Touch::Touched,
            Some(_) => Touch::Untouched,
        };
        let opened = !matches!(touch, Touch::Untouched);
        let to = flake::transition(
            tx,
            row,
            Event::Failed {
                run: run.into(),
                touch,
            },
            &c,
        )?;
        if !opened && to.is_some() {
            out.push(flake_id(row));
        }
    }
    Ok(out)
}

/// The register: open and owned flakes first, then fixed, then proved and won't-fix; by test within each. A row whose
/// state cannot be read is left out and logged by name.
pub fn list(conn: &Connection) -> Result<Vec<Flake>, urdr::SqliteError> {
    let mut st = conn
        .prepare("select id from entity where kind = 'flake' and retired_tx is null order by n")?;
    let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut all = Vec::new();
    for id in ids {
        if let Some(e) = entity::by_id(conn, &id)? {
            match of(&e) {
                Ok(f) => all.push(f),
                Err(c) => tracing::warn!("{}", crate::lifecycle::Refused::Corrupt(c)),
            }
        }
    }
    let rank = |f: &Flake| match f.state {
        State::Open { .. } | State::Owned { .. } => 0,
        State::Fixed { .. } => 1,
        State::Proved { .. } | State::WontFix { .. } => 2,
    };
    all.sort_by(|a, b| (rank(a), &a.test).cmp(&(rank(b), &b.test)));
    Ok(all)
}

#[cfg(test)]
mod tests;
