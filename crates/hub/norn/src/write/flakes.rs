//! The flake register (work tracking §5.6; `docs/develop/coordination.md`, "Flakes"): one `flake` entity per test that
//! failed where nothing touched it, `flake:<12 hex>` (a hash of the test's row name), `status` its state and `data
//! {test, first_run, last_run, count, owner?, commit?, greens}`.
//! - a failing row of a run whose branch did not touch its package or case opens one, or counts again
//!   ([`from_run`]); a gate's `flaky` hold (a row that failed, then passed on the same tree) opens one too;
//! - `open → owned → fixed { commit } → proved`: a fixed flake is proved by `work.flake-proof-runs` green runs of its
//!   test after the fix; a failure after the fix opens it again.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Origin};
use urdr::graph::{Tx, WriteError};

/// A flake's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum FlakeState {
    Open,
    Owned,
    Fixed { commit: String },
    Proved,
}

impl FlakeState {
    pub fn word(&self) -> &'static str {
        match self {
            FlakeState::Open => "open",
            FlakeState::Owned => "owned",
            FlakeState::Fixed { .. } => "fixed",
            FlakeState::Proved => "proved",
        }
    }
}

/// One flake, as the register lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Flake {
    pub id: String,
    pub test: String,
    pub first_run: String,
    pub last_run: String,
    pub count: u32,
    pub owner: Option<String>,
    pub state: FlakeState,
    /// Green runs since the fix.
    pub greens: u32,
}

fn refused(t: impl Into<String>) -> WriteError {
    WriteError::Refused(t.into())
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

/// E as a flake.
pub fn of(e: &Ent) -> Flake {
    let d = &e.data;
    let s = |k: &str| d[k].as_str().unwrap_or("").to_owned();
    let state = match e.status.as_deref().unwrap_or("open") {
        "owned" => FlakeState::Owned,
        "fixed" => FlakeState::Fixed {
            commit: s("commit"),
        },
        "proved" => FlakeState::Proved,
        _ => FlakeState::Open,
    };
    Flake {
        id: e.id.clone(),
        test: s("test"),
        first_run: s("first_run"),
        last_run: s("last_run"),
        count: d["count"].as_u64().unwrap_or(0) as u32,
        owner: d["owner"].as_str().map(str::to_owned),
        state,
        greens: d["greens"].as_u64().unwrap_or(0) as u32,
    }
}

fn word(what: &str, v: &str) -> Result<(), WriteError> {
    if v.is_empty() || v.len() > 500 || v.chars().any(char::is_control) {
        return Err(refused(format!(
            "a flake's {what} is a name of 1 to 500 bytes, not {v:?}"
        )));
    }
    Ok(())
}

fn live(tx: &Tx<'_>, test: &str) -> Result<Option<Ent>, WriteError> {
    Ok(entity::by_id(tx.sql(), &flake_id(test))?
        .filter(|e| e.kind == "flake" && e.retired_tx.is_none()))
}

fn patch(tx: &mut Tx<'_>, e: &Ent, status: Option<&str>, data: Value) -> Result<(), WriteError> {
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            status: status.map(|s| Some(s.to_owned())),
            data_patch: Some(data),
            ..Changes::default()
        },
    )?;
    Ok(())
}

/// TEST failed in RUN where nothing touched it: a new flake, or one more count of the one there (a fixed or proved one
/// opens again: the fix did not hold).  Its id.
pub fn failed(tx: &mut Tx<'_>, test: &str, run: &str) -> Result<String, WriteError> {
    word("test", test)?;
    word("run", run)?;
    let id = flake_id(test);
    match live(tx, test)? {
        Some(e) => {
            let f = of(&e);
            if f.last_run == run {
                return Ok(id);
            }
            let status = match f.state {
                FlakeState::Fixed { .. } | FlakeState::Proved => {
                    Some(if f.owner.is_some() { "owned" } else { "open" })
                }
                _ => None,
            };
            patch(
                tx,
                &e,
                status,
                json!({"last_run": run, "count": f.count + 1, "greens": 0}),
            )?;
        }
        None => {
            entity::create(
                tx,
                EntityNew {
                    id: id.clone(),
                    kind: "flake".into(),
                    project: None,
                    title: Some(format!("flaky: {test}")),
                    status: Some("open".into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({"test": test, "first_run": run, "last_run": run, "count": 1, "greens": 0}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
        }
    }
    Ok(id)
}

/// The flake of TEST is OWNER's to fix.
pub fn own(tx: &mut Tx<'_>, test: &str, owner: &str) -> Result<String, WriteError> {
    word("owner", owner)?;
    let e = live(tx, test)?.ok_or_else(|| refused(format!("no flake for {test}")))?;
    patch(tx, &e, Some("owned"), json!({"owner": owner}))?;
    Ok(e.id)
}

/// The flake of TEST was fixed at COMMIT: its proof runs start.
pub fn fixed(tx: &mut Tx<'_>, test: &str, commit: &str) -> Result<String, WriteError> {
    word("commit", commit)?;
    let e = live(tx, test)?.ok_or_else(|| refused(format!("no flake for {test}")))?;
    patch(
        tx,
        &e,
        Some("fixed"),
        json!({"commit": commit, "greens": 0}),
    )?;
    Ok(e.id)
}

/// TEST passed in RUN: a fixed flake counts a green run, and is proved at PROOF_RUNS of them.  True when it is proved
/// now.
pub fn passed(tx: &mut Tx<'_>, test: &str, run: &str, proof_runs: u32) -> Result<bool, WriteError> {
    // stub (red first): a green run counts nothing yet
    if proof_runs > 0 {
        return Ok(false);
    }
    let Some(e) = live(tx, test)? else {
        return Ok(false);
    };
    let f = of(&e);
    if !matches!(f.state, FlakeState::Fixed { .. }) || f.last_run == run {
        return Ok(false);
    }
    let greens = f.greens + 1;
    let proved = greens >= proof_runs.max(1);
    patch(
        tx,
        &e,
        proved.then_some("proved"),
        json!({"greens": greens, "last_run": run}),
    )?;
    Ok(proved)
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

/// RUN failed on the rows FAILED; its branch changed the paths CHANGED against its target: each failing row whose
/// package or case the branch did not touch is a flake.  The flakes it opened or counted.
pub fn from_run(
    tx: &mut Tx<'_>,
    run: &str,
    failed_rows: &[String],
    changed: &[String],
) -> Result<Vec<String>, WriteError> {
    let mut out = Vec::new();
    // stub (red first): no row is judged yet
    for row in failed_rows.iter().take(0) {
        if !touched(row, changed) {
            out.push(failed(tx, row, run)?);
        }
    }
    Ok(out)
}

/// The register: open and owned flakes first, then fixed, then proved; by test within each.
pub fn list(conn: &Connection) -> Result<Vec<Flake>, urdr::SqliteError> {
    let mut st = conn
        .prepare("select id from entity where kind = 'flake' and retired_tx is null order by n")?;
    let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut all = Vec::new();
    for id in ids {
        if let Some(e) = entity::by_id(conn, &id)? {
            all.push(of(&e));
        }
    }
    let rank = |f: &Flake| match f.state {
        FlakeState::Open | FlakeState::Owned => 0,
        FlakeState::Fixed { .. } => 1,
        FlakeState::Proved => 2,
    };
    all.sort_by(|a, b| (rank(a), &a.test).cmp(&(rank(b), &b.test)));
    Ok(all)
}

#[cfg(test)]
mod tests;
