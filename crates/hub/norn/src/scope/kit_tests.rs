//! Fixtures for the policy's tests: a schema-7 file in a temp folder, the guard with norn's rules, writes
//! through the primitives with `Tx::for_test`. `test-hooks` opens them to the tools' tests in `verk`.
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use sha1::{Digest, Sha1};
use urdr::Connection;
use urdr::graph::entity::{self, EntityNew, Home, Origin};
use urdr::graph::guard::Guard;
use urdr::graph::schema::GRAPH_DDL;
use urdr::graph::{Class, Tx, TxMeta, WriteError};

use crate::project::{self, ProjectRef};

pub fn guard() -> Arc<Guard> {
    let mut g = Guard::default();
    crate::grants::register(&mut g);
    Arc::new(g)
}

/// The store at FILE for an async test (the tools' tests in `verk`): opened on a blocking thread.
pub async fn coord_at(file: PathBuf) -> crate::store::CoordDb {
    saman::spawn_blocking("test-hop", move |b| crate::store::CoordDb::spawn(b, &file))
        .await
        .unwrap()
}

/// A fresh schema-7 file (its folder, its path, a connection).
pub fn db() -> (tempfile::TempDir, PathBuf, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("work.db");
    let conn = urdr::open_fixture(&path).unwrap();
    conn.execute_batch(GRAPH_DDL).unwrap();
    (dir, path, conn)
}

/// F in a tx of META, committed when it answers `Ok`.
pub fn write<R>(
    conn: &mut Connection,
    meta: TxMeta,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, WriteError>,
) -> Result<R, WriteError> {
    let mut tx = Tx::for_test(conn, meta, guard());
    let r = f(&mut tx);
    if r.is_ok() {
        tx.commit_for_test().unwrap();
    }
    r
}

pub fn user() -> TxMeta {
    TxMeta::new("user", Class::User, "test")
}

/// The project SLUG, as git would resolve it (a made-up root commit, the root `/nowhere/SLUG`).
pub fn project_ref(slug: &str) -> ProjectRef {
    let sha: String = Sha1::digest(slug.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    ProjectRef::fixture(&format!("/nowhere/{slug}"), slug, &[&sha])
}

/// The project SLUG ([`project_ref`]), registered: its `n`.
pub fn project(conn: &mut Connection, slug: &str) -> i64 {
    let root = project_ref(slug);
    write(conn, TxMeta::new("hub", Class::System, "test"), |tx| {
        project::register(tx, &root)
    })
    .unwrap()
}

/// A task TITLE in PROJECT written by META's class: its `n`.
pub fn task(conn: &mut Connection, meta: TxMeta, project: i64, title: &str) -> i64 {
    write(conn, meta, |tx| {
        entity::create(
            tx,
            EntityNew {
                id: format!("task:t-{title}"),
                kind: "task".into(),
                home: Home::project(project),
                title: Some(title.into()),
                status: Some("open".into()),
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: Origin::Recorded,
                source: None,
            },
        )
    })
    .unwrap()
    .n
}
