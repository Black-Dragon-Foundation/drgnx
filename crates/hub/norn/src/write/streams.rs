//! The stream records (editing model §5; docs/develop/streams.md): `stream:<id>`, one entity for each stream of the hub's
//! stream store, whose data names the store's id, the branch of a trunk and the task of a fork, and a `stream_of` link from
//! the stream to its task. Only the streams' own methods write them (`streams/open` and `streams/fork`, as the hub in the
//! system class: the guard's rule checks the tx's tool, so the scan and the hub's housekeeping are refused too); an agent,
//! a user or an outside connection never does. The entity is a pointer into the stream store, never a second copy of the stream's state.

use crate::store::{CoordError, WTx};
use serde_json::{Value, json};
use urdr::graph::entity::{self, EntityNew, Home, Origin};
use urdr::graph::guard::{self, Guard, Target};
use urdr::graph::link;
use urdr::graph::{Class, TxMeta, WriteError};

/// The refusal text for a write of a stream record by anyone else.
pub const HUB_ONLY: &str = "stream records are the hub's";

/// The tools that write a `stream:` record: the hub's own `streams/*` methods (`tx_meta` names a front method's tool
/// `proto:<method>`). The streams' service is the one writer of these records; no other system-class writer (the scan, the
/// hooks, the housekeeping) passes.
const WRITER_TOOLS: [&str; 2] = ["proto:streams/open", "proto:streams/fork"];

/// The guard's rule for kind `stream`: written through the streams' own methods only.
fn rule(_: &urdr::Connection, meta: &TxMeta, _: f64, _: Target<'_>) -> Result<(), WriteError> {
    if WRITER_TOOLS.contains(&meta.tool.as_str()) {
        Ok(())
    } else {
        Err(WriteError::Refused(HUB_ONLY.into()))
    }
}

/// Put the rules of `stream` into GUARD: the system class, and then only the streams' own methods.
pub fn register(guard: &mut Guard) {
    guard::register(guard, "stream", Class::System, HUB_ONLY);
    guard::register_rule(guard, "stream", rule);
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
            home: task.as_ref().map_or(Home::HUB, Home::like),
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
    use crate::store::tests::db7;
    use serde_json::json;
    use urdr::graph::entity::{self, EntityNew, Origin};

    /// A transaction as the streams' own method `tool` writes it (the hub, system class).
    fn tx_for<'a>(c: &'a mut urdr::Connection, tool: &str) -> WTx<'a> {
        let mut g = Guard::default();
        crate::grants::register(&mut g);
        WTx::for_test(
            c,
            TxMeta::new("hub", Class::System, tool),
            std::sync::Arc::new(g),
        )
    }

    fn task(tx: &mut WTx<'_>) -> i64 {
        entity::create(
            tx,
            EntityNew {
                id: "task:t1".into(),
                kind: "task".into(),
                home: Home::found(None, "a fixture"),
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
        let mut tx = tx_for(&mut c, "proto:streams/fork");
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

    /// The streams' service is the one writer of `stream:` records: no class but the system's, and in it no writer but the
    /// streams' own methods (the scan and the hub's housekeeping are system class too).
    #[test]
    fn only_the_streams_own_methods_write_a_stream_record() {
        let mut c = db7();
        for (class, actor, tool) in [
            (Class::Agent, "agent:s1", "proto:streams/fork"),
            (Class::User, "user", "proto:streams/fork"),
            (Class::Ext, "ext:s2", "proto:streams/fork"),
            (Class::System, "scan:/w", "scan"),
            (Class::System, "hub", "proto:coord/anything"),
            (Class::System, "hub", "test"),
        ] {
            let mut g = Guard::default();
            crate::grants::register(&mut g);
            let mut tx = WTx::for_test(
                &mut c,
                TxMeta::new(actor, class, tool),
                std::sync::Arc::new(g),
            );
            assert_eq!(
                put(&mut tx, 9, Some("main"), None),
                Err(CoordError::Refused(HUB_ONLY.into())),
                "{actor} through {tool}"
            );
        }
        let mut tx = tx_for(&mut c, "proto:streams/open");
        assert_eq!(
            put(&mut tx, 9, Some("main"), None),
            Ok("stream:9".to_owned())
        );
    }
}
