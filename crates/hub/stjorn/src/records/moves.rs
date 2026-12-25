//! Moved-file maps as records (work tracking §5.4; `docs/develop/records.md`, "Moved files"): each file a ledger's
//! `Moved …` bullets move (`saga::ledger::moves`) is one `move` entity, `move:<12 hex>` (a hash of the ledger, the old
//! path and the new one), `data {from, to, wave, plan?, ledger}`.  The overlap forecast (`starf::overlap`) maps paths
//! through them before it compares two sides.  A move the ledger no longer names is retired.

use norn::recorded::{self, Record};
use norn::store::{CoordDb, CoordError};
use serde_json::json;
use std::path::Path;
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, Origin};
use urdr::graph::{Class, TxMeta};

/// One `move` record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveRec {
    pub from: String,
    pub to: String,
    pub wave: String,
    /// The plan's head entity, when the ledger's plan is in the graph.
    pub plan: Option<String>,
}

/// The id of the move of FROM to TO that LEDGER names.
pub fn move_id(ledger: &Path, from: &str, to: &str) -> String {
    use sha2::{Digest, Sha256};
    let hex: String = Sha256::digest(format!("{}\0{from}\0{to}", ledger.display()))
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("move:{hex}")
}

/// The live moves, oldest first.
pub fn list(c: &urdr::Connection) -> Result<Vec<MoveRec>, CoordError> {
    let mut st = c.prepare(
        "select json_extract(data, '$.from'), json_extract(data, '$.to'), \
         coalesce(json_extract(data, '$.wave'), ''), json_extract(data, '$.plan') \
         from entity where kind = 'move' and retired_tx is null order by n",
    )?;
    let rows = st.query_map([], |r| {
        Ok(MoveRec {
            from: r.get(0)?,
            to: r.get(1)?,
            wave: r.get(2)?,
            plan: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The moves LEDGER's TEXT names, as records (PLAN: its plan's head): made when missing, retired when the ledger no
/// longer names them.  How many it holds now.
pub async fn record(
    db: &CoordDb,
    ledger: &Path,
    plan: Option<String>,
    text: &str,
) -> villa::Result<usize> {
    let found: Vec<(String, saga::ledger::Moved)> = saga::ledger::moves(text)
        .into_iter()
        .map(|m| (move_id(ledger, &m.from, &m.to), m))
        .collect();
    let count = found.len();
    let file = ledger.to_string_lossy().into_owned();
    db.write(
        TxMeta::new("hub", Class::System, "records:moves"),
        move |tx| {
            let stale: Vec<(i64, String)> = {
                let mut st = tx.sql().prepare(
                    "select n, id from entity where kind = 'move' and retired_tx is null \
                     and json_extract(data, '$.ledger') = ?1",
                )?;
                st.query_map([&file], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?
            };
            for (n, id) in stale {
                if !found.iter().any(|(i, _)| *i == id) {
                    recorded::retire(tx, n)?;
                }
            }
            // a move is of its plan's project
            let of = match &plan {
                Some(id) => entity::by_id(tx.sql(), id)?,
                None => None,
            };
            let home = match of {
                Some(of) => Home::like(&of),
                None => norn::project::home_of_writer(tx),
            };
            for (id, m) in &found {
                match entity::by_id(tx.sql(), id)? {
                    Some(e) if e.retired_tx.is_none() => {}
                    Some(e) => recorded::unretire(tx, e.n)?,
                    None => {
                        recorded::create(
                            tx,
                            Record {
                                id: id.clone(),
                                kind: "move".into(),
                                home,
                                title: Some(format!("{} -> {}", m.from, m.to)),
                                status: None,
                                body: None,
                                data: json!({"from": m.from, "to": m.to, "wave": m.wave, "plan": plan,
                                             "ledger": file}),
                                origin: Origin::Recorded,
                                source: None,
                            },
                        )?;
                    }
                }
            }
            Ok(())
        },
    )
    .await
    .map_err(|e| villa::Error::internal(e.to_string()))?;
    Ok(count)
}
