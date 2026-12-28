//! The runner side's small state, in the job store's own tables (runners rebuild, item 9): a runner's health and a
//! project's allow-lists were `kv` rows written through the queue's second connection. Each is now a row of the store's
//! own, written by the store's connection, so the store has one writer and `kv` holds none of the runners' state. What
//! the user set on a runner (its pause, this machine's switches and opt-ins) is its registry record's, never a row here.

use std::path::Path;

use super::rows::{BadRow, Rows, read};
use super::store::{Store, db, decode, encode};

/// One allow-list as the store keeps it: `(project, class, values)`.
pub type AllowRow = (String, String, Vec<String>);

/// Whether the file of CONN has a `runner_allow` table (runtime.db's numbers 7 to 11 all have the one table).
fn has_allow_table(c: &urdr::Connection) -> villa::Result<bool> {
    c.query_row(
        "select count(*) from sqlite_schema where type = 'table' and name = 'runner_allow'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .map_err(db)
}

impl Store {
    /// Whether the file at PATH exists and has the allow-lists' table (`runtime.db` at the numbers 7 to 11, `jobs.db`).
    pub fn holds_allow_at(b: &saman::Blocking, path: &Path) -> bool {
        eitri::fs::present(b, path)
            && urdr::open_probe(path)
                .map_err(db)
                .and_then(|c| has_allow_table(&c))
                .unwrap_or(false)
    }

    /// Every allow-list of the `runtime.db` or `jobs.db` file at PATH, read without a write and at any schema number; none
    /// when the file is missing or has no such table. Beside them, the lists that cannot be read. The hub must not run (a
    /// stopped hub's file is whole).
    pub fn allow_rows_at(
        b: &saman::Blocking,
        path: &Path,
    ) -> villa::Result<(Vec<AllowRow>, Vec<BadRow>)> {
        if !eitri::fs::present(b, path) {
            return Ok(Default::default());
        }
        let c = urdr::open_probe(path).map_err(db)?;
        if !has_allow_table(&c)? {
            return Ok(Default::default());
        }
        let mut lost = vec![];
        let rows = allow_rows_in(&c, &mut lost)?;
        Ok((rows, lost))
    }

    /// ROWS written into the file at PATH (of SCHEMA's kind: `runtime.db`) by [`Store::put_allow`], the file kept at the
    /// schema number it has (an offline open: nothing is migrated, the file may belong to an older build than this one,
    /// put back by `update --back`). Each row that could not be written is returned with its reason; `Err` when the file
    /// does not open or has no `runner_allow` table, and then no row was written.
    pub fn carry_allow_at(
        b: &saman::Blocking,
        path: &Path,
        schema: &'static urdr::Schema,
        rows: &[AllowRow],
    ) -> villa::Result<Vec<(String, String, villa::Error)>> {
        let c = urdr::open_store(
            b,
            &urdr::StoreSpec {
                path: path.to_path_buf(),
                mode: urdr::Mode::Offline,
                must_exist: false,
                schema: Some(schema),
            },
        )
        .map_err(db)?;
        if !has_allow_table(&c)? {
            return Err(villa::Error::invalid(format!(
                "{} at {} has no runner_allow table",
                schema.file,
                path.display()
            )));
        }
        let mut failed = Vec::new();
        for (project, class, values) in rows {
            if let Err(e) = put_allow_in(&c, project, class, values) {
                failed.push((project.clone(), class.clone(), e));
            }
        }
        Ok(failed)
    }

    /// PROJECT's CLASS allow-list is VALUES now (empty: the list is gone with its row).
    pub fn put_allow(
        &mut self,
        project: &str,
        class: &str,
        values: &[String],
    ) -> villa::Result<()> {
        let (project, class, values) = (project.to_string(), class.to_string(), values.to_vec());
        self.stage_op(super::store::row_op(move |tx| {
            put_allow_in(tx, &project, &class, &values)
        }));
        Ok(())
    }
}

/// The readers the tests of the store itself use.
#[cfg(any(test, feature = "test-support"))]
impl Store {
    /// Every allow-list kept: `(project, class, values)`, by project and class.
    pub fn allow_rows(&self) -> Vec<AllowRow> {
        self.read_sync(|c| allow_rows_in(c, &mut vec![]).unwrap_or_default())
    }
}

/// PROJECT's CLASS allow-list is VALUES now on C (empty: the list is gone with its row).
pub(super) fn put_allow_in(
    c: &urdr::Connection,
    project: &str,
    class: &str,
    values: &[String],
) -> villa::Result<()> {
    if values.is_empty() {
        c.execute(
            "delete from runner_allow where project = ?1 and class = ?2",
            [project, class],
        )
        .map_err(db)?;
    } else {
        c.execute(
            "insert into runner_allow(project, class, body) values (?1, ?2, ?3) \
             on conflict(project, class) do update set body = excluded.body",
            (project, class, encode(&values)?),
        )
        .map_err(db)?;
    }
    Ok(())
}

/// Every allow-list on C: `(project, class, values)`, by project and class.
/// One that cannot be read is in LOST.
pub(super) fn allow_rows_in(
    c: &urdr::Connection,
    lost: &mut Vec<BadRow>,
) -> villa::Result<Vec<AllowRow>> {
    let q = Rows {
        table: "runner_allow",
        keys: 2,
        sql: "select project, class, body from runner_allow order by project, class",
        then: "nothing on this allow-list is allowed until the user sets it again",
    };
    read(c, &q, &[], lost, |r| {
        Ok((r.col(0)?, r.col(1)?, decode(&r.col::<String>(2)?)?))
    })
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use crate::runners::fitness::Fitness;
    use crate::runners::health::Health;

    // [D] pure (a file): what the runner side keeps is in the store's tables, read back after a restart, and `kv` holds
    // none of it
    #[test]
    fn health_allow_lists_and_features_are_the_stores_own_rows_not_kv() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            {
                let mut s = store(b, dir.path());
                s.set_fitness("r1", Some(&Fitness::with_health(Health::Healthy { at: 5 })))
                    .unwrap();
                s.put_allow("p1", "image", &["sha256:aa".into(), "sha256:bb".into()])
                    .unwrap();
                s.put_allow("p1", "host", &["h".into()]).unwrap();
                s.put_allow("p2", "image", &["sha256:cc".into()]).unwrap();
                assert_eq!(s.kv_count(), 0, "no kv row of the runners' state");
            }
            let mut s = reload(b, dir.path());
            assert_eq!(s.fitness("r1").health(), &Health::Healthy { at: 5 });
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
            // an emptied list and a runner gone leave no row
            s.put_allow("p2", "image", &[]).unwrap();
            s.set_fitness("r1", None).unwrap();
            assert_eq!(s.allow_rows().len(), 2);
            assert_eq!(s.kv_count(), 0);
        })
        .unwrap();
    }
}
