//! `work.db` schema 16 → 17: the lifecycles' rows (work tracking w5, `norn::lifecycle`).
//!
//! Each kind's state moves into its row's `status` and `data.state` (the one store each lifecycle reads); the fields
//! that held it before leave `data`. A row the old writers left in a form no state reads is moved to the nearest
//! state that says so:
//! - **task:** `blocked` (dependencies are links now, readiness one function) and a `waiting` with nothing it waits on
//!   become `open`; `data.blocked` goes;
//! - **merge:** one queued before merges named their repository is `refused` (manual: "queued before merges named
//!   their repository"), or `landed` with its sha and time when it landed;
//! - **lane:** `data.current` becomes `data.state.task`; a waiting lane's wait is its `waits_for`, a paused one says it
//!   was paused before lanes kept a reason;
//! - **flake:** `owner`, `commit` and `greens` become the state's (`who`, `commit`, `by`, `runs`; a fixed flake's proof
//!   starts again at the move);
//! - **grant:** a revoked one was revoked by the user;
//! - **card:** a withdrawn one says it was withdrawn before cards kept a reason.
//!
//! The entity rows are written through urdr (one tx of the hub's, `migrate17`), so their history keeps the move. The
//! move is one `BEGIN IMMEDIATE` transaction. A crash leaves schema 16 as it was.

use std::sync::Arc;

use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Ent};
use urdr::graph::guard::Guard;
use urdr::graph::{Class, Tx, TxMeta, WriteError};

/// The schema this module makes.
pub const SCHEMA: u32 = 17;

/// Why a merge from before schema 17 is refused.
pub const OLD_MERGE: &str = "queued before merges named their repository";

/// Move the schema-16 file on CONN to 17, in one transaction; `Ok(false)` when the file is not schema 16 when the
/// transaction holds the lock (another process moved it, or it is another schema): nothing is done.
pub fn upgrade(conn: &mut Connection) -> Result<bool, urdr::SqliteError> {
    conn.execute_batch("begin immediate")?;
    let out = (|| {
        let schema: Option<String> = conn
            .query_row("select value from kv where key = 'schema'", [], |r| {
                r.get(0)
            })
            .map(Some)
            .or_else(|e| match e {
                urdr::SqliteError::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })?;
        if schema.as_deref().map(str::trim) != Some("16") {
            return Ok(false);
        }
        rows(conn)?;
        conn.execute(
            "insert or replace into kv (key, value) values ('schema', ?1)",
            [SCHEMA.to_string()],
        )?;
        Ok(true)
    })();
    match out {
        Ok(done) => {
            conn.execute_batch("commit").inspect_err(|_| {
                crate::rollback(conn);
            })?;
            Ok(done)
        }
        Err(e) => {
            crate::rollback(conn);
            Err(e)
        }
    }
}

/// A refused write of the move as the step's error (the guard never refuses the hub's own tx: a refusal is a bug).
fn sql_err(e: WriteError) -> urdr::SqliteError {
    urdr::SqliteError::ToSqlConversionFailure(Box::new(std::io::Error::other(e.to_string())))
}

/// The rows of every lifecycle kind, moved in the open transaction.
fn rows(conn: &mut Connection) -> Result<(), urdr::SqliteError> {
    // cards are no graph rows: plain SQL
    conn.execute(
        "update card set data = json_set(coalesce(case when json_valid(data) and json_type(data) = 'object' \
         then data end, '{}'), '$.state', json(?1)) \
         where state = 'withdrawn' and json_extract(data, '$.state.why') is null",
        [json!({"follow_up": null, "why": ["moot", "withdrawn before cards kept a reason"]}).to_string()],
    )?;
    let ids: Vec<i64> = {
        let mut st = conn.prepare(
            "select n from entity where retired_tx is null \
             and kind in ('task', 'merge', 'lane', 'flake', 'grant') order by n",
        )?;
        st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    let last: f64 = conn.query_row("select coalesce(max(at), 0) from tx", [], |r| r.get(0))?;
    let at = last.max(
        stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64()),
    );
    // the changes first: a file with nothing to move gets no tx row
    let mut changes = Vec::new();
    for n in ids {
        if let Some(e) = entity::by_n(conn, n)?
            && let Some(c) = change(&e, at)
        {
            changes.push((n, c));
        }
    }
    if changes.is_empty() {
        return Ok(());
    }
    let mut guard = Guard::default();
    crate::grants::register(&mut guard);
    let meta = TxMeta::new("hub", Class::System, "migrate17");
    let mut tx = Tx::in_rule(conn, meta, at, Arc::new(guard))?;
    for (n, c) in changes {
        entity::update(&mut tx, n, None, c).map_err(sql_err)?;
    }
    tx.release_in_rule()
}

/// The change that moves E into its lifecycle's form, or none when it is in it already.
fn change(e: &Ent, now: f64) -> Option<Changes> {
    let d = &e.data;
    let st = &d["state"];
    let status = e.status.as_deref().unwrap_or("");
    let set = |status: &str, patch: Value| {
        Some(Changes {
            status: Some(Some(status.to_owned())),
            data_patch: Some(patch),
            ..Changes::default()
        })
    };
    let s = |k: &str| d[k].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    match e.kind.as_str() {
        "task" => match status {
            "blocked" => set("open", json!({"blocked": null, "state": null})),
            "waiting" if st["on"].is_null() => set("open", json!({"blocked": null, "state": null})),
            _ if !d["blocked"].is_null() => set(status, json!({"blocked": null})),
            _ => None,
        },
        "merge" if d["repo"].is_null() => {
            let gone = json!({"head": null, "gate_run": null, "sha": null, "at": null, "reason": null,
                              "repo": "", "generation": 0});
            let mut patch = gone;
            match (status, s("sha")) {
                ("landed", Some(sha)) => {
                    patch["state"] = json!({"sha": sha, "at": d["at"].as_f64().unwrap_or(now)});
                    set("landed", patch)
                }
                _ => {
                    patch["state"] = json!({"why": ["manual", OLD_MERGE]});
                    set("refused", patch)
                }
            }
        }
        "lane" if st.is_null() => {
            let (word, state) = match status {
                "working" => ("working", json!({"task": s("current")})),
                "waiting" => {
                    let waits: Vec<&str> = d["waits_for"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    let on = if waits.is_empty() {
                        "what it waited on was not kept".to_owned()
                    } else {
                        waits.join(", ")
                    };
                    ("waiting", json!({ "on": on }))
                }
                "paused" => (
                    "paused",
                    json!({"why": "paused before lanes kept a reason"}),
                ),
                _ => ("idle", json!({})),
            };
            set(word, json!({"current": null, "state": state}))
        }
        "flake" if st.is_null() => {
            let gone = |state: Value| json!({"owner": null, "commit": null, "greens": null, "state": state});
            match status {
                "owned" => match s("owner") {
                    Some(who) => set("owned", gone(json!({ "who": who }))),
                    None => set("open", gone(json!({"runs": [s("last_run")]}))),
                },
                "fixed" => set(
                    "fixed",
                    gone(
                        json!({"commit": s("commit").unwrap_or_else(|| "unknown".into()),
                                "since": now, "by": s("owner").unwrap_or_else(|| "user".into()), "runs": []}),
                    ),
                ),
                "proved" => set(
                    "proved",
                    gone(
                        json!({"commit": s("commit").unwrap_or_else(|| "unknown".into()), "runs": []}),
                    ),
                ),
                _ => set(
                    "open",
                    gone(json!({"runs": s("last_run").into_iter().collect::<Vec<_>>()})),
                ),
            }
        }
        "grant" if status == "revoked" && st["by"].is_null() => {
            set("revoked", json!({"state": {"by": "user"}}))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A schema-16 file moves to 17 once; a second move does nothing.
    #[test]
    fn sixteen_moves_to_seventeen_once() {
        let mut c = crate::store::tests::db16();
        assert!(upgrade(&mut c).unwrap());
        let schema: String = c
            .query_row("select value from kv where key = 'schema'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(schema, SCHEMA.to_string());
        assert!(!upgrade(&mut c).unwrap());
    }

    /// The old forms move into their lifecycle's: each row then reads as a state of its kind, and the fields that held
    /// the state before are gone.
    #[test]
    fn old_rows_read_as_states_after_the_move() {
        use crate::lifecycle::{flake, lane, merge, task};
        use urdr::graph::entity::{EntityNew, Origin};
        let mut c = crate::store::tests::db16();
        let rows = [
            (
                "lane:1",
                "lane",
                "working",
                json!({"current": "task:x", "waits_for": []}),
            ),
            (
                "merge:1",
                "merge",
                "gating",
                json!({"branch": "b", "head": "h", "gate_run": "run:1"}),
            ),
            (
                "merge:2",
                "merge",
                "landed",
                json!({"branch": "b", "sha": "abc", "at": 3.0}),
            ),
            (
                "flake:1",
                "flake",
                "fixed",
                json!({"test": "t", "owner": "agent:a", "commit": "abc", "greens": 1}),
            ),
            ("task:1", "task", "blocked", json!({"blocked": ["task:y"]})),
        ];
        let mut tx = crate::store::tests::tx_of(&mut c);
        for (id, kind, status, data) in rows {
            entity::create(
                &mut tx,
                EntityNew {
                    id: id.into(),
                    kind: kind.into(),
                    project: None,
                    title: Some(id.into()),
                    status: Some(status.into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data,
                    origin: Origin::Recorded,
                    source: None,
                },
            )
            .unwrap();
        }
        tx.commit_for_test().unwrap();
        assert!(upgrade(&mut c).unwrap());
        let row = |id: &str| {
            let e = entity::by_id(&c, id).unwrap().unwrap();
            (e.status.unwrap(), e.data)
        };
        let (w, d) = row("lane:1");
        assert_eq!(
            lane::of("lane:1", &w, &d),
            Ok(lane::State::Working {
                task: Some("task:x".into())
            })
        );
        assert!(d["current"].is_null());
        let (w, d) = row("merge:1");
        assert!(matches!(
            merge::of("merge:1", &w, &d),
            Ok(merge::State::Refused { .. })
        ));
        assert!(d["gate_run"].is_null() && d["head"].is_null());
        let (w, d) = row("merge:2");
        assert!(matches!(
            merge::of("merge:2", &w, &d),
            Ok(merge::State::Landed { .. })
        ));
        let (w, d) = row("flake:1");
        assert!(matches!(
            flake::of("flake:1", &w, &d),
            Ok(flake::State::Fixed { .. })
        ));
        assert!(d["greens"].is_null() && d["owner"].is_null());
        let (w, d) = row("task:1");
        assert_eq!(task::of("task:1", &w, &d), Ok(task::State::Open));
        assert!(d["blocked"].is_null());
    }
}
