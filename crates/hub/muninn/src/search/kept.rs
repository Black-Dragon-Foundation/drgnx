//! STUB (red run): the kept facts live in `runtime.db`'s `kv`, as before; the real store replaces this.

use std::path::Path;

pub fn spawn(hub_dir: &Path) -> villa::Result<(urdr::Store, urdr::Handle)> {
    vitni::runtime_db::open(hub_dir)
}

pub async fn open(
    hub_dir: &Path,
    _runtime: &urdr::Handle,
) -> villa::Result<(urdr::Store, urdr::Handle)> {
    spawn(hub_dir)
}

pub async fn consent(db: &urdr::Handle, kind: &str) -> Option<String> {
    crate::gateway::kv_get(db, &format!("kept.consent.{kind}")).await
}

pub async fn put_consent(db: &urdr::Handle, kind: &str, body: &str) {
    crate::gateway::kv_set(db, &format!("kept.consent.{kind}"), body).await
}

pub async fn install(db: &urdr::Handle, model: &str) -> Option<String> {
    crate::gateway::kv_get(db, &format!("kept.install.{model}")).await
}

pub async fn pin(db: &urdr::Handle, provider: &str) -> Option<String> {
    crate::gateway::kv_get(db, &format!("kept.pin.{provider}")).await
}

pub async fn put_pin(db: &urdr::Handle, provider: &str, sha256: &str) {
    crate::gateway::kv_set(db, &format!("kept.pin.{provider}"), sha256).await
}

pub async fn del_pin(_db: &urdr::Handle, _provider: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::{kv_get, kv_set};
    use crate::search::download::Consent;
    use crate::search::install::{By, Event, Installs};
    use crate::search::{
        store_consent, store_engine_consent, stored_consent, stored_engine_consent,
    };

    fn run(f: impl std::future::Future<Output = ()>) {
        saman::block_on_current(f)
    }

    /// A schema change of runtime.db: the file is left at a number below the chain's base (as an older binary leaves
    /// it), so the next open, through the schema manager, backs it up and makes it again, empty (what every update that
    /// changes runtime.db's schema does).
    fn rebuild_runtime_db(hub: &Path) {
        let c = urdr::Connection::open(hub.join("runtime.db")).unwrap();
        c.execute("update meta set value = '6' where key = 'schema'", [])
            .unwrap();
    }

    fn consent_of(model: &str, bytes: u64) -> Consent {
        Consent {
            model: model.into(),
            bytes,
            at: 2.5,
        }
    }

    /// The hub's start of the stores, as `server.rs` does it: runtime.db, then the kept facts' file.
    async fn start(hub: &Path) -> ((urdr::Store, urdr::Handle), (urdr::Store, urdr::Handle)) {
        let runtime = crate::runtime_db::open(hub).unwrap();
        let kept = open(hub, &runtime.1).await.unwrap();
        (runtime, kept)
    }

    /// An update that changes runtime.db's schema makes the file again, empty. The engine's consent and the install row
    /// of its GGUF are not in that file: the engine is installed after it, as before it.
    #[test]
    fn an_update_that_rebuilds_runtime_db_keeps_the_engine_consent_and_install() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            let hub = dir.path();
            let gguf = hrafn_embed::default_gguf();
            let weights = hub.join("engine.gguf");
            eitri::fs::write(&weights, b"w").unwrap();
            let consent = consent_of(gguf.id, 7);
            {
                let (_runtime, (_store, kept)) = start(hub).await;
                store_engine_consent(&kept, &consent).await;
                let installs = Installs::new(kept.clone());
                installs
                    .apply(gguf.id, Event::Start(By::Download))
                    .await
                    .unwrap();
                installs
                    .apply(
                        gguf.id,
                        Event::Done {
                            sha: "s".into(),
                            assets: vec!["a".into()],
                        },
                    )
                    .await
                    .unwrap();
            }
            rebuild_runtime_db(hub);
            let (_runtime, (_store, kept)) = start(hub).await;
            assert_eq!(stored_engine_consent(&kept).await, Some(consent));
            let ready = Installs::new(kept)
                .ready(gguf.id, |assets| {
                    assert_eq!(assets, ["a".to_string()]);
                    vec![(weights.clone(), Some(1))]
                })
                .await;
            assert_eq!(ready.map(|r| r.sha), Some("s".to_string()), "installed");
        })
    }

    /// The built-in model's download consent is kept across a rebuild of runtime.db too.
    #[test]
    fn the_model_consent_survives_a_rebuild_of_runtime_db() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            let consent = consent_of("m", 302);
            {
                let (_runtime, (_store, kept)) = start(dir.path()).await;
                assert_eq!(stored_consent(&kept).await, None);
                store_consent(&kept, &consent).await;
            }
            rebuild_runtime_db(dir.path());
            let (_runtime, (_store, kept)) = start(dir.path()).await;
            assert_eq!(stored_consent(&kept).await, Some(consent));
        })
    }

    /// A server's pinned certificate is kept across a rebuild of runtime.db; forgetting it takes the row away, once.
    #[test]
    fn a_server_pin_survives_a_rebuild_of_runtime_db() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            {
                let (_runtime, (_store, kept)) = start(dir.path()).await;
                put_pin(&kept, "desk", "ab12").await;
                put_pin(&kept, "team", "cd34").await;
            }
            rebuild_runtime_db(dir.path());
            let (_runtime, (_store, kept)) = start(dir.path()).await;
            assert_eq!(pin(&kept, "desk").await.as_deref(), Some("ab12"));
            assert!(del_pin(&kept, "desk").await);
            assert!(!del_pin(&kept, "desk").await, "it was not there");
            assert_eq!(pin(&kept, "desk").await, None);
            assert_eq!(
                pin(&kept, "team").await.as_deref(),
                Some("cd34"),
                "the others stay"
            );
        })
    }

    /// The first start of a hub with this store: the rows an older hub kept in runtime.db's `kv` (the consents, the
    /// installs, the pins) move to it, in one transaction, and leave `kv`; the other keys stay. A second start changes
    /// nothing: the store has rows, so a row that appears in `kv` later is left where it is.
    #[test]
    fn the_carry_over_moves_old_kv_rows_once() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            let hub = dir.path();
            let model = r#"{"model":"m","bytes":302,"at":1.5}"#;
            let engine = r#"{"model":"g","bytes":9,"at":2.5}"#;
            let row = r#"{"state":"installed","sha":"s","assets":[]}"#;
            let old = [
                ("search.consent", model),
                ("search.consent.engine", engine),
                ("search.install.m", row),
                ("vectors.pin.desk", "ab12"),
            ];
            let runtime = crate::runtime_db::open(hub).unwrap();
            for (k, v) in old {
                kv_set(&runtime.1, k, v).await;
            }
            kv_set(&runtime.1, "gateway_port", "7").await;
            let check = |kept: urdr::Handle| {
                let runtime = runtime.1.clone();
                async move {
                    assert_eq!(consent(&kept, "model").await.as_deref(), Some(model));
                    assert_eq!(consent(&kept, "engine").await.as_deref(), Some(engine));
                    assert_eq!(install(&kept, "m").await.as_deref(), Some(row));
                    assert_eq!(pin(&kept, "desk").await.as_deref(), Some("ab12"));
                    for (k, _) in old {
                        assert_eq!(kv_get(&runtime, k).await, None, "{k} moved, not copied");
                    }
                    assert_eq!(
                        kv_get(&runtime, "gateway_port").await.as_deref(),
                        Some("7"),
                        "runtime state stays"
                    );
                }
            };
            {
                let (_store, kept) = open(hub, &runtime.1).await.unwrap();
                check(kept).await;
            }
            // a row that comes to `kv` after the move is not taken: the store holds rows
            kv_set(&runtime.1, "search.install.z", row).await;
            let (_store, kept) = open(hub, &runtime.1).await.unwrap();
            check(kept.clone()).await;
            assert_eq!(install(&kept, "z").await, None, "taken once");
            assert_eq!(
                kv_get(&runtime.1, "search.install.z").await.as_deref(),
                Some(row),
                "and left alone"
            );
        })
    }
}
