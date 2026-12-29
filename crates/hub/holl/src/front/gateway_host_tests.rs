//! The front as the model gateway's host ([`hlid::host::Host`]): the answers that have logic of their own.
//!
//! test-pattern: plain (A): each row sets the state through the front and asks the port once.

use super::Front;
use crate::store::WorkDb;
use hefill::seen::{SeenEvent, SeenState, state_of, transition};
use hlid::host::Host;
use runstav::methods::mcp::SessionParams;
use runstav::paths::Env;
use runstav::proof::Cap;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A front whose sessions keep their rows in DIR.  The store stays open as long as the caller holds it.
async fn rig(dir: &Path) -> (Arc<Front>, urdr::Store, urdr::Handle) {
    let at = dir.to_owned();
    let (store, db, front) = crate::clock::blocking(move |b| {
        let (store, db) = crate::runtime_db::open(b, &at).unwrap();
        let front = Arc::new(Front::new(
            Cap::generate().unwrap(),
            at.join("hub-x.sock"),
            WorkDb::spawn(at.join("work.db")).unwrap(),
            norn::store::CoordDb::spawn(b, at.join("work.db")),
        ));
        (store, db, front)
    })
    .await
    .unwrap();
    front.start_owners();
    let env = Env::new(&[("TMPDIR", dir.to_str().unwrap())], front.uid);
    front
        .mcp
        .open_store(env, dir.join("hub-x.sock"), db.clone());
    (front, store, db)
}

#[test]
fn the_gateway_port_serves_the_engine_on_a_session_socket() {
    saman::entry(|_b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (front, _store, _db) = rig(dir.path()).await;
            let p = json!({"agent": "s-1", "sid": "s1", "owner": std::process::id()});
            let p = runstav::decode::typed::<SessionParams>(&p).unwrap().0;
            front.mcp.open(p).await.unwrap();
            let path = Host::session_socket(
                &*front,
                "s1",
                Box::new(|listener, _cancel| {
                    Box::pin(async move {
                        let (mut conn, _) = listener.accept().await.unwrap();
                        conn.write_all(b"engine").await.unwrap();
                    })
                }),
            )
            .await
            .unwrap();
            assert!(path.ends_with("gateway.sock"), "{}", path.display());
            let mut said = String::new();
            let mut conn = tokio::net::UnixStream::connect(&path).await.unwrap();
            conn.read_to_string(&mut said).await.unwrap();
            assert_eq!(said, "engine");
            front.end_now().await;
        })
    })
    .unwrap();
}

#[test]
fn the_gateway_port_resets_a_sessions_seen_ledger() {
    saman::entry(|_b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (front, _store, db) = rig(dir.path()).await;
            db.write(|c| {
                transition(
                    c,
                    "session:s1",
                    SeenEvent::Sent {
                        entries: Vec::new(),
                        keep: 10,
                    },
                )
            })
            .await
            .unwrap();
            Host::tool_results_cleared(&*front, "s1").await;
            let state = db.write(|c| state_of(c, "session:s1")).await.unwrap();
            assert!(matches!(state, Some(SeenState::Reset { .. })), "{state:?}");
            front.end_now().await;
        })
    })
    .unwrap();
}
