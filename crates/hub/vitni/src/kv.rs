//! The key-value table of `runtime.db`: the gateway's port, the settings' last good values, the vector pins.

/// KEY's value in `runtime.db`'s `kv` (the settings' last good values too); none when it has none or does not read.
pub async fn kv_get(db: &urdr::Handle, key: &str) -> Option<String> {
    let owned = key.to_owned();
    let got = db
        .read(move |c| {
            match c.query_row("select value from kv where key = ?1", [owned], |r| r.get(0)) {
                Ok(v) => Ok(Some(v)),
                Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await;
    match got {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(key, "runtime.db's kv does not read: {e}");
            None
        }
    }
}

/// KEY set to VALUE (replacing one); a write that fails is told in the log. For a caller that must not go on when the
/// write failed: [`kv_try_set`].
pub async fn kv_set(db: &urdr::Handle, key: &str, value: &str) {
    if let Err(e) = kv_try_set(db, key, value).await {
        tracing::warn!(key, "{e}");
    }
}

/// KEY set to VALUE (replacing one): an error when the write did not commit (the store's thread ended, the disk is full).
pub async fn kv_try_set(db: &urdr::Handle, key: &str, value: &str) -> villa::Result<()> {
    let (k, v) = (key.to_owned(), value.to_owned());
    db.write(move |c| {
        Ok(c.execute(
            "insert or replace into kv(key, value) values (?1, ?2)",
            (k, v),
        )?)
    })
    .await
    .map(|_| ())
    .map_err(|e| villa::Error::io(format!("cannot write runtime.db's kv ({key}): {e}")))
}

/// KEY gone from `runtime.db`'s `kv`: whether it was there.
pub async fn kv_del(db: &urdr::Handle, key: &str) -> bool {
    let k = key.to_owned();
    match db
        .write(move |c| Ok(c.execute("delete from kv where key = ?1", [k])?))
        .await
    {
        Ok(n) => n > 0,
        Err(e) => {
            tracing::warn!(key, "cannot write runtime.db's kv: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pure (D) over a real `runtime.db`. A deleted key is gone (not kept as an empty value): `kv_get` has none, and a
    /// second delete says it was not there; the other keys stay.
    #[test]
    fn kv_del_removes_the_key() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (store, db) = crate::runtime_db::open(b, dir.path()).unwrap();
            saman::block_on_current(async move {
                kv_set(&db, "vectors.pin.desk", "ab12").await;
                kv_set(&db, "vectors.pin.team", "cd34").await;
                assert!(kv_del(&db, "vectors.pin.desk").await);
                assert_eq!(kv_get(&db, "vectors.pin.desk").await, None);
                let rows: i64 = db
                    .read(|c| {
                        Ok(c.query_row(
                            "select count(*) from kv where key = 'vectors.pin.desk'",
                            [],
                            |r| r.get(0),
                        )?)
                    })
                    .await
                    .unwrap();
                assert_eq!(rows, 0, "no row left behind");
                assert!(!kv_del(&db, "vectors.pin.desk").await);
                assert_eq!(
                    kv_get(&db, "vectors.pin.team").await.as_deref(),
                    Some("cd34")
                );
            });
            store.shutdown();
            drop(dir);
        })
        .unwrap();
    }

    #[test]
    fn a_set_key_is_replaced() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (store, db) = crate::runtime_db::open(b, dir.path()).unwrap();
            saman::block_on_current(async move {
                kv_set(&db, "gateway_port", "1").await;
                kv_set(&db, "gateway_port", "2").await;
                assert_eq!(kv_get(&db, "gateway_port").await.as_deref(), Some("2"));
            });
            store.shutdown();
            drop(dir);
        })
        .unwrap();
    }
}
