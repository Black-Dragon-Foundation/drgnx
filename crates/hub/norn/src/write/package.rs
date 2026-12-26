//! A review package (work tracking §5.13): what a reviewer is given for a task, built from the hub's records alone: the
//! task's text, the hub's run records linked to it (never the runs an implementer's report names), the test edits made
//! after the red run, and the commits. The implementer's own words (its concerns, its claims) are not in it.

use serde_json::{Value, json};
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes, EntityNew, Home, Origin};
use vordr::package::TestEdit;

use crate::lifecycle::Refused;
use crate::scope::Caller;

/// The package of TASK at HEAD, with TEST_EDITS (read from git by the caller); its id.
pub fn build(
    tx: &mut Tx<'_>,
    task: &str,
    head: &str,
    test_edits: &[TestEdit],
    _caller: &Caller,
) -> Result<String, Refused> {
    let t = entity::by_id(tx.sql(), task)?
        .filter(|e| e.kind == "task" && e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind: "task",
            id: task.to_owned(),
        })?;
    let id = format!("review_package:{}", short(&format!("{task}\0{head}")));
    // the hub's run records linked to the task: not what a report says it ran
    let runs: Vec<String> = {
        let mut st = tx.sql().prepare(
            "select r.id from link l join entity r on r.n = l.src \
             where l.kind = 'ran_for' and l.dst = ?1 and l.tx_to = ?2 and r.kind = 'run' and r.retired_tx is null \
             order by r.n",
        )?;
        st.query_map((t.n, urdr::graph::schema::SENTINEL), |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    let edits: Vec<Value> = test_edits
        .iter()
        .map(|e| {
            json!({
                "path": e.path, "flag": "test-edit", "deleted": e.deleted,
                "removed": e.removed, "added": e.added,
            })
        })
        .collect();
    let data = json!({
        "task": task, "head": head, "runs": runs, "test_edits": edits,
        "brief": t.body.clone().unwrap_or_default(),
    });
    if let Some(old) = entity::by_id(tx.sql(), &id)? {
        if old.data != data {
            entity::update(
                tx,
                old.n,
                None,
                Changes {
                    data_patch: Some(data),
                    ..Changes::default()
                },
            )?;
        }
        return Ok(id);
    }
    let p = entity::create(
        tx,
        EntityNew {
            id: id.clone(),
            kind: "review_package".into(),
            home: Home::like(&t),
            title: Some(format!("review package of {task} at {head}")),
            status: Some("done".into()),
            body: None,
            priority: None,
            assignee: None,
            data,
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    crate::recorded::link(tx, p.n, "package_of", t.n, Origin::Recorded, None)?;
    Ok(id)
}

/// The first twelve hex digits of the hash of TEXT.
pub(super) fn short(text: &str) -> String {
    use sha1::{Digest, Sha1};
    Sha1::digest(text)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests;
