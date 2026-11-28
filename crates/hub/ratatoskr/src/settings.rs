//! The settings the hub reads itself live in `hattr`; this module re-exports them, so every `crate::settings::…` path
//! still holds.  [`agents`] (the editors the agents' settings tools ask) lives in `kall`.

pub use hattr::*;

pub use kall::editors as agents;

/// How often the hub looks at its settings files' stamps (real time: a user's edit is outside the hub's clock).
pub const WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// The hub applies an edit of a settings file at once: every [`WATCH_EVERY`] the stamps are looked at, and a changed one
/// reads the files again ([`crate::front::Front::refresh_settings`]: a file that does not parse keeps the last good values
/// and tells the problem, as at start). The task ends with the front.
pub fn watch(front: &std::sync::Arc<crate::front::Front>) {
    let weak = std::sync::Arc::downgrade(front);
    // outside the virtual clock's tracking: it looks at files the hub does not write
    crate::clock::spawn_untracked("settings:watch", async move {
        let mut tick = crate::clock::real_interval(WATCH_EVERY);
        loop {
            tick.tick().await;
            let Some(front) = weak.upgrade() else {
                return;
            };
            let settings = front.settings.clone();
            if crate::clock::blocking(move || settings.files_changed())
                .await
                .unwrap_or(false)
            {
                front.refresh_settings().await;
            }
        }
    });
}

/// The install migration's second half: the `setting:records-adopt:*` and `setting:only-user-closes` rows of an
/// earlier work.db are written to their settings files, then deleted (only the ones that landed). A start with no such
/// row reads and writes nothing; a hub never prompts here, so a failure is a warning and the row stays for next start.
pub async fn move_old_rows(front: &crate::front::Front) {
    let rows: Vec<(String, String)> = front
        .writer
        .db
        .read(|c| {
            let mut q = c.prepare("select key, value from kv where key like 'setting:%'")?;
            let rows = q
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .filter_map(Result::ok)
                .collect();
            Ok(rows)
        })
        .await
        .unwrap_or_default();
    if rows.is_empty() {
        return;
    }
    let settings = front.settings.clone();
    let taken = rows.clone();
    let landed = match crate::clock::blocking(move || settings.take_old_rows(&taken)).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("the old setting rows were not moved: {e}");
            return;
        }
    };
    if landed.is_empty() {
        return;
    }
    let caller = crate::dispatch::Caller {
        class: runstav::registry::Class::Service,
        sid: None,
        job: None,
        conn_id: 0,
    };
    let n = landed.len();
    let done = front
        .writer
        .write(&caller, "settings/move-rows", move |tx| {
            for k in &landed {
                tx.sql().execute("delete from kv where key = ?1", [k])?;
            }
            Ok(())
        })
        .await;
    match done {
        Ok(()) => tracing::info!("{n} old setting rows are settings files now"),
        Err(e) => tracing::warn!("the old setting rows were moved but not deleted: {e:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::effects::tests::front_in;

    async fn rows(f: &crate::front::Front) -> Vec<String> {
        f.writer
            .db
            .read(|c| {
                let mut q =
                    c.prepare("select key from kv where key like 'setting:%' order by key")?;
                let r = q
                    .query_map([], |r| r.get::<_, String>(0))?
                    .flatten()
                    .collect();
                Ok(r)
            })
            .await
            .unwrap()
    }

    #[test]
    fn old_setting_rows_become_files_and_are_deleted_once() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let config = dir.path().join("config");
            std::fs::create_dir_all(&config).unwrap();
            let f = front_in(dir.path());
            let (_store, runtime) = crate::runtime_db::open(dir.path()).unwrap();
            f.settings.open(config, runtime);
            let caller = crate::runner::user();
            f.writer
                .write(&caller, "test/rows", |tx| {
                    for (k, v) in [
                        ("setting:records-adopt:/gone/for/good", "off"),
                        ("setting:only-user-closes", "true"),
                    ] {
                        tx.sql().execute(
                            "insert or replace into kv (key, value) values (?1, ?2)",
                            [k, v],
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            move_old_rows(&f).await;
            assert_eq!(rows(&f).await, Vec::<String>::new());
            assert!(f.settings.only_user_closes_for(None));
            assert!(
                f.settings
                    .adopt_off(std::path::Path::new("/gone/for/good/below"))
            );
            // a second start has nothing to move and changes nothing
            move_old_rows(&f).await;
            assert!(f.settings.only_user_closes_for(None));
        })
    }

    #[test]
    fn a_row_that_cannot_land_stays() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            // the settings are never opened: no config folder, so no write lands
            let f = front_in(dir.path());
            let caller = crate::runner::user();
            f.writer
                .write(&caller, "test/rows", |tx| {
                    tx.sql().execute(
                        "insert or replace into kv (key, value) values ('setting:only-user-closes', 'true')",
                        [],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            move_old_rows(&f).await;
            assert_eq!(rows(&f).await, vec!["setting:only-user-closes".to_owned()]);
        })
    }
}
