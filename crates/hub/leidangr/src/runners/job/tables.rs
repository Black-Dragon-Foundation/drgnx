//! The runner side's small state, in the job store's own tables (runners rebuild, item 9): a runner's health, a project's
//! allow-lists and this machine's opt-in features were `kv` rows written through the queue's second connection. Each is
//! now a row of the store's own, written by the store's connection, so the store has one writer and `kv` holds none of
//! the runners' state.

use std::path::Path;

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
            && urdr::open_readonly(path)
                .map_err(db)
                .and_then(|c| has_allow_table(&c))
                .unwrap_or(false)
    }

    /// Every allow-list of the `runtime.db` or `jobs.db` file at PATH, read without a write and at any schema number; none
    /// when the file is missing or has no such table. The hub must not run (a stopped hub's file is whole).
    pub fn allow_rows_at(b: &saman::Blocking, path: &Path) -> villa::Result<Vec<AllowRow>> {
        if !eitri::fs::present(b, path) {
            return Ok(vec![]);
        }
        let c = urdr::open_readonly(path).map_err(db)?;
        if !has_allow_table(&c)? {
            return Ok(vec![]);
        }
        allow_rows_in(&c)
    }

    /// ROWS written into the `runtime.db` file at PATH by [`Store::put_allow`], the file kept at the schema number it
    /// has (nothing is migrated: the file may belong to an older build than this one, put back by `update --back`). Each
    /// row that could not be written is returned with its reason; `Err` when the file does not open or has no
    /// `runner_allow` table, and then no row was written.
    pub fn carry_allow_at(
        b: &saman::Blocking,
        path: &Path,
        rows: &[AllowRow],
    ) -> villa::Result<Vec<(String, String, villa::Error)>> {
        let found: u32 = urdr::open_readonly(path)
            .map_err(db)?
            .query_row("select value from meta where key = 'schema'", [], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db)?
            .parse()
            .map_err(db)?;
        let c = urdr::open_store(
            b,
            &urdr::StoreSpec {
                path: path.to_path_buf(),
                mode: urdr::Mode::ReadWriteExisting {
                    expect_schema: found,
                    synchronous_full: true,
                },
                schema: None,
            },
        )
        .map_err(db)?;
        if !has_allow_table(&c)? {
            return Err(villa::Error::invalid(format!(
                "runtime.db at schema {found} has no runner_allow table"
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

    /// This machine's opt-in features for PROJECT are FEATURES now (empty: none, and no row).
    pub fn put_local_features(&mut self, project: &str, features: &[String]) -> villa::Result<()> {
        let (project, features) = (project.to_string(), features.to_vec());
        self.stage_op(super::store::row_op(move |tx| {
            if features.is_empty() {
                tx.execute("delete from local_feature where project = ?1", [&project])
                    .map_err(db)?;
            } else {
                tx.execute(
                    "insert into local_feature(project, body) values (?1, ?2) \
                     on conflict(project) do update set body = excluded.body",
                    (&project, encode(&features)?),
                )
                .map_err(db)?;
            }
            Ok(())
        }));
        Ok(())
    }

    /// This machine's switch SWITCH is VALUE now (`runner switch`): its row of `local_switch`. A switch at its default
    /// has no row (VALUE none), so the missing row is the default.
    pub fn put_local_switch(&mut self, switch: Switch, value: Option<i64>) -> villa::Result<()> {
        self.stage_op(super::store::row_op(move |tx| {
            match value {
                None => tx
                    .execute("delete from local_switch where name = ?1", [switch.name()])
                    .map(|_| ())
                    .map_err(db)?,
                Some(v) => tx
                    .execute(
                        "insert into local_switch(name, value) values (?1, ?2) \
                         on conflict(name) do update set value = excluded.value",
                        (switch.name(), v),
                    )
                    .map(|_| ())
                    .map_err(db)?,
            }
            Ok(())
        }));
        Ok(())
    }
}

/// A switch of this machine, by the name of its row in `local_switch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    /// `jobs`: a row of 0 only while the user keeps this machine's jobs off.
    Jobs,
    /// `battery-ok`: a row of 1 only while jobs may start on battery.
    BatteryOk,
    /// `heavy-until`: the end of the laptop-only mode, unix seconds; a row only while the mode is set.
    HeavyUntil,
    /// `max-job-mib`: the per-job memory ceiling; a row only while it is set.
    MaxJobMib,
}

impl Switch {
    fn name(self) -> &'static str {
        match self {
            Switch::Jobs => "jobs",
            Switch::BatteryOk => "battery-ok",
            Switch::HeavyUntil => "heavy-until",
            Switch::MaxJobMib => "max-job-mib",
        }
    }
}

/// The switches of this machine as the file holds them: what a start gives the local runner. A missing row is the
/// switch's default (jobs on, battery not ok, no mode, no ceiling).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalSwitches {
    pub jobs_on: bool,
    pub battery_ok: bool,
    pub heavy_until: Option<u64>,
    pub max_job_mib: Option<u64>,
}

impl Default for LocalSwitches {
    fn default() -> LocalSwitches {
        LocalSwitches {
            jobs_on: true,
            battery_ok: false,
            heavy_until: None,
            max_job_mib: None,
        }
    }
}

/// The readers the tests of the store itself use.
#[cfg(any(test, feature = "test-support"))]
impl Store {
    /// Every allow-list kept: `(project, class, values)`, by project and class.
    pub fn allow_rows(&self) -> Vec<AllowRow> {
        self.read_sync(|c| allow_rows_in(c).unwrap_or_default())
    }

    /// This machine's opt-in features by project, as kept.
    pub fn local_feature_rows(&self) -> Vec<(String, Vec<String>)> {
        self.read_sync(|c| feature_rows_in(c).unwrap_or_default())
    }

    /// Whether the file says this machine takes jobs.
    pub fn local_jobs_row(&self) -> bool {
        self.read_sync(|c| local_switches_in(c).unwrap_or_default().jobs_on)
    }
}

/// This machine's switches on C, each from its row (none: the default). `jobs` is off only for a row of 0, and
/// `battery-ok` on only for a row that is not 0; a ceiling or a mode of 0 is none.
pub(super) fn local_switches_in(c: &urdr::Connection) -> villa::Result<LocalSwitches> {
    let mut st = c
        .prepare("select name, value from local_switch")
        .map_err(db)?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db)?;
    let mut out = LocalSwitches::default();
    for (name, value) in rows {
        let positive = u64::try_from(value).ok().filter(|v| *v > 0);
        match name.as_str() {
            "jobs" => out.jobs_on = value != 0,
            "battery-ok" => out.battery_ok = value != 0,
            "heavy-until" => out.heavy_until = positive,
            "max-job-mib" => out.max_job_mib = positive,
            _ => {}
        }
    }
    Ok(out)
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
pub(super) fn allow_rows_in(c: &urdr::Connection) -> villa::Result<Vec<AllowRow>> {
    let mut st = c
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
}

/// This machine's opt-in features by project on C.
pub(super) fn feature_rows_in(c: &urdr::Connection) -> villa::Result<Vec<(String, Vec<String>)>> {
    let mut st = c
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
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use crate::runners::health::Health;

    // [D] pure (a file): what the runner side keeps is in the store's tables, read back after a restart, and `kv` holds
    // none of it
    #[test]
    fn health_allow_lists_and_features_are_the_stores_own_rows_not_kv() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            {
                let mut s = store(b, dir.path());
                s.set_health("r1", Some(&Health::Unproven)).unwrap();
                s.put_allow("p1", "image", &["sha256:aa".into(), "sha256:bb".into()])
                    .unwrap();
                s.put_allow("p1", "host", &["h".into()]).unwrap();
                s.put_allow("p2", "image", &["sha256:cc".into()]).unwrap();
                s.put_local_features("p1", &["podman".into()]).unwrap();
                assert_eq!(s.kv_count(), 0, "no kv row of the runners' state");
            }
            let mut s = reload(b, dir.path());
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
        })
        .unwrap();
    }
}
