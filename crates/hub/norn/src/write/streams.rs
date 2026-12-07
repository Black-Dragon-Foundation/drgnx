//! The stream records (editing model §5; docs/develop/streams.md): `stream:<id>`, one entity for each stream of the hub's
//! stream store, whose data names the store's id, the branch of a trunk and the task of a fork, and a `stream_of` link from
//! the stream to its task. Only the system class writes them (the guard's rule is by class, as `always` and `huddle`), and
//! the hub is the only code that calls [`put`] as that class; an agent, a user or an outside connection never does. The entity is a pointer into the stream store, never a second copy of the stream's state.

use crate::store::{CoordError, WTx};
use serde_json::{Value, json};
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::guard::{self, Guard};
use urdr::graph::link;
use urdr::graph::tx::Class;

/// The refusal text for a write of a stream record by anyone else.
pub const HUB_ONLY: &str = "stream records are the hub's";

/// Put the class rule of `stream` into GUARD: only a system-class author writes it.
pub fn register(guard: &mut Guard) {
    guard::register(guard, "stream", Class::System, HUB_ONLY);
}

/// Make the record `stream:ID` (the stream store's id), with the BRANCH of a trunk and the TASK entity (`n`) of a fork, and
/// the `stream_of` link to the task; a repeat changes nothing. Answers its id. Only the hub writes it.
pub fn put(
    tx: &mut WTx<'_>,
    id: u64,
    branch: Option<&str>,
    task: Option<i64>,
) -> Result<String, CoordError> {
    let eid = format!("stream:{id}");
    if entity::by_id(tx.sql(), &eid)?.is_some() {
        return Ok(eid);
    }
    let task = match task {
        Some(n) => Some(
            entity::by_n(tx.sql(), n)?
                .ok_or_else(|| CoordError::Refused(format!("there is no task entity {n}")))?,
        ),
        None => None,
    };
    let mut data = json!({ "store_id": id });
    if let Some(b) = branch {
        data["branch"] = json!(b);
    }
    if let Some(t) = &task {
        data["task"] = json!(t.id);
    }
    let created = entity::create(
        tx,
        EntityNew {
            id: eid.clone(),
            kind: "stream".into(),
            project: task.as_ref().and_then(|t| t.project),
            title: Some(match branch {
                Some(b) => format!("trunk of {b}"),
                None => format!("stream {id}"),
            }),
            status: None,
            body: None,
            priority: None,
            assignee: None,
            data,
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    if let Some(t) = task {
        link::add(
            tx,
            created.n,
            "stream_of",
            t.n,
            None,
            Origin::Recorded,
            None,
        )?;
    }
    Ok(eid)
}

/// The data of the record `stream:ID`, if there is one.
pub fn get(tx: &mut WTx<'_>, id: u64) -> Result<Option<Value>, CoordError> {
    Ok(entity::by_id(tx.sql(), &format!("stream:{id}"))?.map(|e| e.data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{db7, tx_of};
    use serde_json::json;
    use urdr::graph::entity::{self, EntityNew, Origin};
    use urdr::graph::tx::TxMeta;

    fn task(tx: &mut WTx<'_>) -> i64 {
        entity::create(
            tx,
            EntityNew {
                id: "task:t1".into(),
                kind: "task".into(),
                project: None,
                title: Some("t".into()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: Origin::Recorded,
                source: None,
            },
        )
        .unwrap()
        .n
    }

    #[test]
    fn a_fork_writes_the_stream_entity_and_its_link_once() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let t = task(&mut tx);
        let id = put(&mut tx, 5, None, Some(t)).unwrap();
        assert_eq!(id, "stream:5");
        assert_eq!(put(&mut tx, 5, None, Some(t)).unwrap(), id, "a repeat");
        let e = entity::by_id(tx.sql(), &id).unwrap().expect("the entity");
        assert_eq!(e.kind, "stream");
        assert_eq!(e.data["store_id"], json!(5));
        assert_eq!(e.data["task"], json!("task:t1"));
        let links: i64 = tx
            .sql()
            .query_row(
                "select count(*) from link where kind = 'stream_of' and src = ?1 and dst = ?2",
                [e.n, t],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(links, 1, "one link, not one for each write");
        let n: i64 = tx
            .sql()
            .query_row(
                "select count(*) from entity where kind = 'stream'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        let trunk = put(&mut tx, 1, Some("main"), None).unwrap();
        assert_eq!(trunk, "stream:1");
        let e = entity::by_id(tx.sql(), &trunk).unwrap().expect("the trunk");
        assert_eq!(e.data["branch"], json!("main"));
        assert!(e.data.get("task").is_none());
    }

    #[test]
    fn an_agent_never_writes_a_stream_record() {
        let mut c = db7();
        for (class, actor) in [
            (Class::Agent, "agent:s1"),
            (Class::User, "user"),
            (Class::Ext, "ext:s2"),
        ] {
            let mut g = Guard::default();
            crate::grants::register(&mut g);
            let mut tx = WTx::for_test(
                &mut c,
                TxMeta::new(actor, class, "test"),
                std::sync::Arc::new(g),
            );
            assert_eq!(
                put(&mut tx, 9, Some("main"), None),
                Err(CoordError::Refused(HUB_ONLY.into())),
                "{actor}"
            );
        }
    }
}
