//! The work graph's side of a history hit (§11B, "graph links"): which task, plan and session a commit belongs to. A
//! commit the work tools recorded is a `commit:<sha>` entity (the sha may be abbreviated), linked `implements` to its
//! task; the task's `data.parent` is its plan and the commit's `data.session` its session.

use std::collections::HashMap;

/// What the graph says of one commit.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommitLinks {
    pub task: Option<String>,
    pub plan: Option<String>,
    pub session: Option<String>,
}

/// The shortest abbreviation a `commit:` id may use to name a full sha (git's own default).
const MIN_ABBREV: usize = 7;

/// The links of those of SHAS (full) the graph has as a `commit` entity, by its full or an abbreviated sha (at least
/// seven characters), keyed by the sha given. Read only; a link that ended (`tx_to` set) does not count.
pub fn links(
    graph: &urdr::Connection,
    shas: &[String],
) -> villa::Result<HashMap<String, CommitLinks>> {
    let err = |e: urdr::sql::Error| villa::Error::io(format!("the work graph: {e}"));
    let mut commit = graph
        .prepare(
            "select n, data from entity where kind = 'commit' and retired_tx is null
               and length(id) >= 7 + ?2 and ?1 like substr(id, 8) || '%' order by length(id) desc limit 1",
        )
        .map_err(err)?;
    let mut task = graph
        .prepare(
            "select e.id, json_extract(e.data, '$.parent') from link l join entity e on e.n = l.dst
              where l.src = ?1 and l.kind = 'implements' and l.tx_to = 4611686018427387904 and e.kind = 'task'
              order by l.tx_from desc limit 1",
        )
        .map_err(err)?;
    let mut out = HashMap::new();
    for sha in shas {
        if sha.len() < MIN_ABBREV || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let found: Option<(i64, String)> = commit
            .query_row(urdr::sql::params![sha, MIN_ABBREV as i64], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map(Some)
            .or_else(|e| match e {
                urdr::sql::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })
            .map_err(err)?;
        let Some((n, data)) = found else {
            continue;
        };
        let session = serde_json::from_str::<serde_json::Value>(&data)
            .ok()
            .and_then(|d| d.get("session")?.as_str().map(str::to_owned));
        let (task, plan) = task
            .query_row([n], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map(|(t, p)| (Some(t), p))
            .or_else(|e| match e {
                urdr::sql::Error::QueryReturnedNoRows => Ok((None, None)),
                e => Err(e),
            })
            .map_err(err)?;
        out.insert(
            sha.clone(),
            CommitLinks {
                task,
                plan,
                session,
            },
        );
    }
    Ok(out)
}
