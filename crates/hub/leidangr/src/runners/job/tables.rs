//! The runner side's small state, in the job store's own tables (runners rebuild, item 9): a runner's health, a project's
//! allow-lists and this machine's opt-in features were `kv` rows written through the queue's second connection. Each is
//! now a row of the store's own, written by the store's connection, so the store has one writer and `kv` holds none of
//! the runners' state.

use super::store::{Store, db, decode, encode};

impl Store {
    /// PROJECT's CLASS allow-list is VALUES now (empty: the list is gone with its row).
    pub fn put_allow(
        &mut self,
        project: &str,
        class: &str,
        values: &[String],
    ) -> villa::Result<()> {
        if values.is_empty() {
            self.c
                .execute(
                    "delete from runner_allow where project = ?1 and class = ?2",
                    [project, class],
                )
                .map_err(db)?;
        } else {
            self.c
                .execute(
                    "insert into runner_allow(project, class, body) values (?1, ?2, ?3) \
                     on conflict(project, class) do update set body = excluded.body",
                    (project, class, encode(&values)?),
                )
                .map_err(db)?;
        }
        Ok(())
    }

    /// Every allow-list kept: `(project, class, values)`, by project and class.
    pub fn allow_rows(&self) -> Vec<(String, String, Vec<String>)> {
        let read = || -> villa::Result<Vec<(String, String, Vec<String>)>> {
            let mut st = self
                .c
                .prepare("select project, class, body from runner_allow order by project, class")
                .map_err(db)?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(db)?;
            rows.map(|r| {
                let (p, c, b) = r.map_err(db)?;
                Ok((p, c, decode(&b)?))
            })
            .collect()
        };
        read().unwrap_or_default()
    }

    /// This machine's opt-in features for PROJECT are FEATURES now (empty: none, and no row).
    pub fn put_local_features(&mut self, project: &str, features: &[String]) -> villa::Result<()> {
        if features.is_empty() {
            self.c
                .execute("delete from local_feature where project = ?1", [project])
                .map_err(db)?;
        } else {
            self.c
                .execute(
                    "insert into local_feature(project, body) values (?1, ?2) \
                     on conflict(project) do update set body = excluded.body",
                    (project, encode(&features)?),
                )
                .map_err(db)?;
        }
        Ok(())
    }

    /// This machine's opt-in features by project, as kept.
    pub fn local_feature_rows(&self) -> Vec<(String, Vec<String>)> {
        let read = || -> villa::Result<Vec<(String, Vec<String>)>> {
            let mut st = self
                .c
                .prepare("select project, body from local_feature order by project")
                .map_err(db)?;
            let rows = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(db)?;
            rows.map(|r| {
                let (p, b) = r.map_err(db)?;
                Ok((p, decode(&b)?))
            })
            .collect()
        };
        read().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use crate::runners::health::Health;

    // [D] pure (a file): what the runner side keeps is in the store's tables, read back after a restart, and `kv` holds
    // none of it
    #[test]
    fn health_allow_lists_and_features_are_the_stores_own_rows_not_kv() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = store(dir.path());
            s.set_health("r1", Some(&Health::Unproven)).unwrap();
            s.put_allow("p1", "image", &["sha256:aa".into(), "sha256:bb".into()])
                .unwrap();
            s.put_allow("p1", "host", &["h".into()]).unwrap();
            s.put_allow("p2", "image", &["sha256:cc".into()]).unwrap();
            s.put_local_features("p1", &["podman".into()]).unwrap();
            assert_eq!(s.kv_count(), 0, "no kv row of the runners' state");
        }
        let mut s = reload(dir.path());
        assert_eq!(s.health("r1"), Health::Unproven);
        assert_eq!(
            s.allow_rows(),
            vec![
                ("p1".to_string(), "host".to_string(), vec!["h".to_string()]),
                (
                    "p1".to_string(),
                    "image".to_string(),
                    vec!["sha256:aa".to_string(), "sha256:bb".to_string()]
                ),
                (
                    "p2".to_string(),
                    "image".to_string(),
                    vec!["sha256:cc".to_string()]
                ),
            ]
        );
        assert_eq!(
            s.local_feature_rows(),
            vec![("p1".to_string(), vec!["podman".to_string()])]
        );
        // an emptied list and a runner gone leave no row
        s.put_allow("p2", "image", &[]).unwrap();
        s.put_local_features("p1", &[]).unwrap();
        s.set_health("r1", None).unwrap();
        assert_eq!(s.allow_rows().len(), 2);
        assert!(s.local_feature_rows().is_empty());
        assert_eq!(s.kv_count(), 0);
    }
}
