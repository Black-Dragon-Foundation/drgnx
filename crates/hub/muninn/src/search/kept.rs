//! `<state>/hub/search.db`: what the user decided about Hrafn, and what was installed because of it. A source store: an
//! update moves the file forward and never makes it again (`runtime.db`, a live store, is made again by an update that
//! changes its schema, and so lost these rows).
//!
//! One table, `kept(kind, name, body)`, with these kinds:
//!
//! - `consent`: the user's consent to download (`model`: the built-in model's, `engine`: the local engine's GGUF and
//!   asset); the body is the consent as JSON ([`super::download::Consent`]);
//! - `install`: a model's install row (`name` is the model), as JSON ([`super::install::Install`]);
//! - `pin`: a vector server's pinned certificate (`name` is the provider), its sha256;
//! - `serving`: this machine's vector server runs; the body is the address that it was asked for. The row is there after
//!   the end of a process that had the server on, so the next process can tell the user that it is off.
//!
//! The one writer of each kind: consent by [`put_consent`] (the consent calls of `search/mod.rs`), the install row by
//! [`super::install::Installs::apply`] through [`put_install`], the pin by [`put_pin`] and [`del_pin`] (the pin on first
//! use, and `search/forget-pin`), the server's row by [`put_serving`] and [`take_serving`]. Every write goes through this module.
//!
//! The first hub that opens the file takes over the rows an older hub kept in `runtime.db`'s `kv` ([`take_over_at`]).

use runstav::stores::{Kind, Stores};
#[cfg(any(test, feature = "test-support"))]
use std::path::Path;

/// The one table.
const TABLES: &str = "\
create table kept(kind text not null, name text not null, body text not null, primary key(kind, name)) without rowid;";

fn create() -> String {
    TABLES.to_string()
}

/// `search.db`'s schema chain: a source store (the user's decisions), the number in `meta.schema`.
pub static SCHEMA: urdr::Schema = urdr::Schema {
    file: "search.db",
    place: urdr::schema::Place::One(urdr::schema::Root::State, "hub/search.db"),
    class: urdr::schema::Class::Source,
    base: 1,
    create,
    steps: &[],
    refill: urdr::schema::Refill::None,
    commit: Some(urdr::schema::Commit::Durable),
};

inventory::submit!(urdr::schema::Registered(&SCHEMA));

/// Open (or make) `search.db` in HUB_DIR on its own store thread, then take over what an older hub kept in RUNTIME's
/// `kv` (once: only a file that holds no row takes it).
#[cfg(any(test, feature = "test-support"))]
pub async fn open(
    hub_dir: &Path,
    runtime: &urdr::Handle,
    disks: &urdr::disk::Disks,
) -> villa::Result<(urdr::Store, urdr::Handle)> {
    open_at(&Stores::under(hub_dir), runtime, disks).await
}

/// Open (or make) `search.db` where STORES has it, then take over what an older hub kept in RUNTIME's `kv` (once: only a
/// file that holds no row takes it).
async fn open_at(
    stores: &Stores,
    runtime: &urdr::Handle,
    disks: &urdr::disk::Disks,
) -> villa::Result<(urdr::Store, urdr::Handle)> {
    let (stores, disks) = (stores.clone(), disks.clone());
    let (store, kept) = crate::clock::blocking(move |b| spawn_at(b, &stores, &disks)).await??;
    carry_over(runtime, &kept).await?;
    Ok((store, kept))
}

/// `search.db` in HUB_DIR on its own store thread (0600, WAL, every commit synced: a user's decision), made or moved
/// forward by its schema; nothing moved in from `runtime.db` (`open` does that).
#[cfg(any(test, feature = "test-support"))]
pub fn spawn(b: &saman::Blocking, hub_dir: &Path) -> villa::Result<(urdr::Store, urdr::Handle)> {
    spawn_on(b, hub_dir, &urdr::disk::Disks::default())
}

/// [`spawn`] with the store on DISKS (the hub's: one pressure for each disk of its stores).
#[cfg(any(test, feature = "test-support"))]
pub fn spawn_on(
    b: &saman::Blocking,
    hub_dir: &Path,
    disks: &urdr::disk::Disks,
) -> villa::Result<(urdr::Store, urdr::Handle)> {
    spawn_at(b, &Stores::under(hub_dir), disks)
}

/// `search.db` where STORES has it ([`Stores::to_open`]), on its own store thread, with the store on DISKS (0600, WAL, every
/// commit synced: a user's decision). Nothing moves in from `runtime.db` ([`take_over_at`] does that).
pub fn spawn_at(
    b: &saman::Blocking,
    stores: &Stores,
    disks: &urdr::disk::Disks,
) -> villa::Result<(urdr::Store, urdr::Handle)> {
    let path = stores.to_open(b, Kind::Search)?;
    let spec = urdr::StoreSpec {
        path: path.clone(),
        mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
        must_exist: stores.must_exist(Kind::Search),
        schema: Some(&SCHEMA),
    };
    urdr::Store::spawn_on(b, spec, disks, saman::beat::Health::Shown).map_err(|e| match e {
        urdr::Error::Busy { .. } => {
            villa::Error::unavailable(format!("cannot open {}: {e}", path.display()))
        }
        e => villa::Error::io(format!("cannot open {}: {e}", path.display())),
    })
}

/// A test's `search.db` in DIR, beside a `runtime.db` that holds nothing to move.
#[cfg(test)]
pub(crate) async fn open_test(dir: &Path) -> (urdr::Store, urdr::Handle) {
    let at = dir.to_owned();
    let (runtime, handle) = crate::clock::blocking(move |b| crate::runtime_db::open(b, &at))
        .await
        .unwrap()
        .unwrap();
    let opened = open(dir, &handle, &urdr::disk::Disks::default())
        .await
        .unwrap();
    // `runtime.db` was only read for what to move: it ends here, joined, so the next open of it in this process (a
    // test's restart) finds its lease free. A drop on the runtime only asks its thread to end.
    drop(handle);
    end_test(runtime).await;
    opened
}

/// A test's end for STORE: its thread stopped and joined, on a blocking thread (never a blocking stop on the runtime), so
/// the next open of the file finds no thread on it. A dropped store only queues its stop.
#[cfg(test)]
pub(crate) async fn end_test(store: urdr::Store) {
    saman::spawn_blocking("test: a store ends", move |_b| store.shutdown())
        .await
        .unwrap();
}

/// The rows an older hub kept in `runtime.db`'s `kv`, by key: `(kind, name)` of the row each becomes.
fn moved(key: &str) -> Option<(&'static str, String)> {
    match key {
        "search.consent" => Some(("consent", "model".into())),
        "search.consent.engine" => Some(("consent", "engine".into())),
        _ => key
            .strip_prefix("search.install.")
            .map(|m| ("install", m.to_owned()))
            .or_else(|| {
                key.strip_prefix("vectors.pin.")
                    .map(|p| ("pin", p.to_owned()))
            }),
    }
}

/// The move, once: when the store holds no row and RUNTIME's `kv` holds old ones, they go into the store in one
/// transaction, then out of `kv` (the other keys stay). A crash between the two leaves the old rows in `kv` unread: the
/// store has rows by then, so they are never taken a second time.
async fn carry_over(runtime: &urdr::Handle, kept: &urdr::Handle) -> villa::Result<()> {
    let io = |what: &'static str| move |e: urdr::Error| villa::Error::io(format!("{what}: {e}"));
    let held: i64 = kept
        .read(|c| Ok(c.query_row("select count(*) from kept", [], |r| r.get(0))?))
        .await
        .map_err(io("search.db does not read"))?;
    if held > 0 {
        return Ok(());
    }
    let old = old_rows(runtime).await?;
    if old.is_empty() {
        return Ok(());
    }
    let rows: Vec<(&'static str, String, String)> = old
        .iter()
        .filter_map(|(k, v)| moved(k).map(|(kind, name)| (kind, name, v.clone())))
        .collect();
    kept.write(move |c| {
        for (kind, name, body) in &rows {
            c.execute(
                "insert or replace into kept(kind, name, body) values (?1, ?2, ?3)",
                (kind, name, body),
            )?;
        }
        Ok(())
    })
    .await
    .map_err(io("search.db does not take the old rows"))?;
    // `kv`'s one writer deletes them
    for (key, _) in &old {
        crate::gateway::kv_del(runtime, key).await;
    }
    Ok(())
}

/// The rows of `runtime.db`'s `kv` that an older hub kept there, by key.
async fn old_rows(runtime: &urdr::Handle) -> villa::Result<Vec<(String, String)>> {
    runtime
        .read(|c| {
            let mut st = c.prepare(
                "select key, value from kv where key in ('search.consent', 'search.consent.engine') \
                 or key like 'search.install.%' or key like 'vectors.pin.%'",
            )?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .map_err(|e| villa::Error::io(format!("runtime.db's kv does not read: {e}")))
}

/// [`take_over_at`] with the file in HUB_DIR.
#[cfg(test)]
async fn take_over(
    hub_dir: &Path,
    runtime: &urdr::Handle,
    disks: &urdr::disk::Disks,
) -> villa::Result<()> {
    take_over_at(&Stores::under(hub_dir), runtime, disks).await
}

/// In the hub, before the process of the search opens the file: what an older hub kept in RUNTIME's `kv` goes into
/// the `search.db` of STORES, and the file is closed again. With no such row the file is not opened: the process of a hub that
/// was killed can have it for a moment still.
pub async fn take_over_at(
    stores: &Stores,
    runtime: &urdr::Handle,
    disks: &urdr::disk::Disks,
) -> villa::Result<()> {
    if old_rows(runtime).await?.is_empty() {
        return Ok(());
    }
    let (store, kept) = open_at(stores, runtime, disks).await?;
    drop(kept);
    crate::clock::blocking(move |_b| store.shutdown()).await
}

async fn get(db: &urdr::Handle, kind: &'static str, name: &str) -> Option<String> {
    let owned = name.to_owned();
    let got = db
        .read(move |c| {
            match c.query_row(
                "select body from kept where kind = ?1 and name = ?2",
                (kind, owned),
                |r| r.get(0),
            ) {
                Ok(v) => Ok(Some(v)),
                Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await;
    match got {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(kind, name, "search.db does not read: {e}");
            None
        }
    }
}

async fn put(db: &urdr::Handle, kind: &'static str, name: &str, body: &str) {
    let (n, b) = (name.to_owned(), body.to_owned());
    if let Err(e) = db
        .write(move |c| {
            Ok(c.execute(
                "insert or replace into kept(kind, name, body) values (?1, ?2, ?3)",
                (kind, n, b),
            )?)
        })
        .await
    {
        tracing::warn!(kind, name, "cannot write search.db: {e}");
    }
}

/// The consent of KIND (`model` or `engine`) as JSON, if the user gave one.
pub async fn consent(db: &urdr::Handle, kind: &str) -> Option<String> {
    get(db, "consent", kind).await
}

/// The consent of KIND, kept.
pub async fn put_consent(db: &urdr::Handle, kind: &str, body: &str) {
    put(db, "consent", kind, body).await
}

/// MODEL's install row as JSON.
pub async fn install(db: &urdr::Handle, model: &str) -> Option<String> {
    get(db, "install", model).await
}

/// MODEL's install row, kept.
pub async fn put_install(db: &urdr::Handle, model: &str, body: &str) {
    put(db, "install", model, body).await
}

/// MODEL's install row read, changed by CHANGE and written, as one job of the store's writer: no other change of the
/// row runs between the read and the write. CHANGE gets the row's JSON (none: no row) and gives the JSON to write (none:
/// leave the row) with its answer. None when the store does not answer.
pub async fn change_install<T: Send + 'static>(
    db: &urdr::Handle,
    model: &str,
    change: impl FnOnce(Option<String>) -> (Option<String>, T) + Send + 'static,
) -> Option<T> {
    let owned = model.to_owned();
    let done = db
        .write(move |c| {
            let old = match c.query_row(
                "select body from kept where kind = 'install' and name = ?1",
                [owned.as_str()],
                |r| r.get(0),
            ) {
                Ok(v) => Some(v),
                Err(urdr::SqliteError::QueryReturnedNoRows) => None,
                Err(e) => return Err(e.into()),
            };
            let (body, out) = change(old);
            if let Some(body) = body {
                c.execute(
                    "insert or replace into kept(kind, name, body) values ('install', ?1, ?2)",
                    (owned.as_str(), body),
                )?;
            }
            Ok(out)
        })
        .await;
    match done {
        Ok(out) => Some(out),
        Err(e) => {
            tracing::warn!(model, "search.db does not take the install row: {e}");
            None
        }
    }
}

/// The vector server runs, asked for at LISTEN.
pub async fn put_serving(db: &urdr::Handle, listen: &str) {
    put(db, "serving", "", listen).await
}

/// The address of the vector server that was on, taken away: it is off now.
pub async fn take_serving(db: &urdr::Handle) -> Option<String> {
    let listen = get(db, "serving", "").await?;
    let gone = db
        .write(|c| Ok(c.execute("delete from kept where kind = 'serving'", [])?))
        .await;
    if let Err(e) = gone {
        tracing::warn!("cannot write search.db: {e}");
    }
    Some(listen)
}

/// PROVIDER's pinned certificate sha256.
pub async fn pin(db: &urdr::Handle, provider: &str) -> Option<String> {
    get(db, "pin", provider).await
}

/// PROVIDER's pinned certificate sha256, kept.
pub async fn put_pin(db: &urdr::Handle, provider: &str, sha256: &str) {
    put(db, "pin", provider, sha256).await
}

/// PROVIDER's pin forgotten: whether it was there.
pub async fn del_pin(db: &urdr::Handle, provider: &str) -> bool {
    let p = provider.to_owned();
    match db
        .write(move |c| Ok(c.execute("delete from kept where kind = 'pin' and name = ?1", [p])?))
        .await
    {
        Ok(n) => n > 0,
        Err(e) => {
            tracing::warn!(provider, "cannot write search.db: {e}");
            false
        }
    }
}

#[cfg(test)]
mod schema_chain {
    urdr::schema_tests!(super::SCHEMA);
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
    use runstav::stores::Numbers;

    fn run(f: impl std::future::Future<Output = ()>) {
        saman::block_on_current(f)
    }

    /// The search's process opens the file in the folder of its number, and none at number 0.
    #[test]
    fn the_file_is_in_the_folder_of_its_number() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let numbers = Numbers::WITHOUT_STATE_FILE.with(Kind::Search, 2);
            let stores = Stores::at(d.path(), d.path(), numbers);
            eitri::fs::create_dir_all(b, stores.folder(Kind::Search)).unwrap();
            let disks = urdr::disk::Disks::default();
            let missing = spawn_at(b, &stores, &disks).map(drop).unwrap_err();
            let file = stores.file(Kind::Search);
            assert!(
                missing.message().contains(&*file.to_string_lossy()),
                "{missing}"
            );
            assert!(!eitri::fs::present(b, &file), "none is made");
            // as an update makes it, in its own folder
            spawn(b, &stores.folder(Kind::Search)).unwrap().0.shutdown();
            let (store, _h) = spawn_at(b, &stores, &disks).unwrap();
            assert!(!eitri::fs::present(
                b,
                Stores::under(d.path()).file(Kind::Search)
            ));
            store.shutdown();
        })
        .unwrap();
    }

    /// A schema change of runtime.db: the file is left at a number below the chain's base (as an older binary leaves
    /// it), and the update, which alone may do it, makes it again, empty (what every update that changes runtime.db's
    /// schema does). The hub's start after it changes nothing.
    async fn rebuild_runtime_db(hub: &Path) {
        let at = hub.join("runtime.db");
        crate::clock::blocking(move |b| {
            let c = urdr::open_fixture(&at).unwrap();
            c.execute("update meta set value = '6' where key = 'schema'", [])
                .unwrap();
            drop(c);
            let update = urdr::schema::Install {
                commit: "dev",
                backup_root: at.with_file_name("backup"),
                by: urdr::schema::By::Update { accept_loss: true },
                log: urdr::schema::Log::default(),
            };
            drop(urdr::schema::open(b, &crate::runtime_db::SCHEMA, &at, &update).unwrap());
        })
        .await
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
        let runtime = runtime_at(hub).await;
        let kept = open(hub, &runtime.1, &urdr::disk::Disks::default())
            .await
            .unwrap();
        (runtime, kept)
    }

    /// HUB's runtime.db, opened on a blocking thread.
    async fn runtime_at(hub: &Path) -> (urdr::Store, urdr::Handle) {
        let at = hub.to_owned();
        crate::clock::blocking(move |b| crate::runtime_db::open(b, &at))
            .await
            .unwrap()
            .unwrap()
    }

    /// The hub's end of the two stores: both threads joined, so the next start finds no thread on either file (a dropped
    /// store only queues its stop).
    async fn stop(runtime: (urdr::Store, urdr::Handle), kept: urdr::Store) {
        end_test(runtime.0).await;
        end_test(kept).await;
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
            eitri::fs::write_async(&weights, b"w").await.unwrap();
            let consent = consent_of(gguf.id, 7);
            {
                let (runtime, (store, kept)) = start(hub).await;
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
                stop(runtime, store).await;
            }
            rebuild_runtime_db(hub).await;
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
                let (runtime, (store, kept)) = start(dir.path()).await;
                assert_eq!(stored_consent(&kept).await, None);
                store_consent(&kept, &consent).await;
                stop(runtime, store).await;
            }
            rebuild_runtime_db(dir.path()).await;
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
                let (runtime, (store, kept)) = start(dir.path()).await;
                put_pin(&kept, "desk", "ab12").await;
                put_pin(&kept, "team", "cd34").await;
                stop(runtime, store).await;
            }
            rebuild_runtime_db(dir.path()).await;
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

    /// A `search.db` that a newer hub made is refused and left as it is: a source store is never made again.
    #[test]
    fn a_search_db_of_a_newer_hub_is_refused_and_kept() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            let (store, kept) = open_test(dir.path()).await;
            put_pin(&kept, "desk", "ab12").await;
            end_test(store).await;
            let c = urdr::open_fixture(&dir.path().join("search.db")).unwrap();
            c.execute("update meta set value = '2' where key = 'schema'", [])
                .unwrap();
            drop(c);
            let at = dir.path().to_owned();
            assert!(
                crate::clock::blocking(move |b| spawn(b, &at).is_err())
                    .await
                    .unwrap(),
                "a newer source store is refused"
            );
            let c = urdr::open_readonly(&dir.path().join("search.db")).unwrap();
            let rows: i64 = c
                .query_row("select count(*) from kept", [], |r| r.get(0))
                .unwrap();
            assert_eq!(rows, 1, "and left as it was");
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
            let runtime = runtime_at(hub).await;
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
                let (store, kept) = open(hub, &runtime.1, &urdr::disk::Disks::default())
                    .await
                    .unwrap();
                check(kept).await;
                // ended, joined: the next open finds the file's lease free
                end_test(store).await;
            }
            // a row that comes to `kv` after the move is not taken: the store holds rows
            kv_set(&runtime.1, "search.install.z", row).await;
            let (_store, kept) = open(hub, &runtime.1, &urdr::disk::Disks::default())
                .await
                .unwrap();
            check(kept.clone()).await;
            assert_eq!(install(&kept, "z").await, None, "taken once");
            assert_eq!(
                kv_get(&runtime.1, "search.install.z").await.as_deref(),
                Some(row),
                "and left alone"
            );
        })
    }

    /// The hub's start before the process of the search: the old rows are in the store, which the process can open at once;
    /// and with no old row the hub does not open the store, which a process that still ends can have.
    #[test]
    fn the_hub_takes_the_old_rows_over_and_leaves_the_file_to_its_search() {
        run(async {
            let dir = tempfile::tempdir().unwrap();
            let (hub, disks) = (dir.path(), urdr::disk::Disks::default());
            let runtime = runtime_at(hub).await;
            kv_set(&runtime.1, "vectors.pin.desk", "ab12").await;
            take_over(hub, &runtime.1, &disks).await.unwrap();
            let at = hub.to_owned();
            let opened = crate::clock::blocking(move |b| spawn(b, &at)).await;
            let (store, kept) = opened.unwrap().unwrap();
            assert_eq!(pin(&kept, "desk").await.as_deref(), Some("ab12"));

            take_over(hub, &runtime.1, &disks).await.unwrap();
            end_test(store).await;
        })
    }
}
