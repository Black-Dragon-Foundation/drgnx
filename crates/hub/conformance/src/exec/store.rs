//! The `sql_expect` and `db_digest` steps: read-only queries over a database of the hub.

use super::*;

impl Runner<'_> {
    /// `sql_expect`: a read-only query (`path`, default `$DATA/work.db`); its rows must match the pattern `rows`.
    /// `within_ms`: the state the rows name is awaited, the query asked again until they match or the bound passes.
    pub(super) fn sql_expect(&mut self, b: &saman::Blocking, step: &Step) -> R {
        let idx = self.hub_index(None).ok();
        let path = PathBuf::from(match step.obj.get("path") {
            Some(_) => self.text(b, idx, step, "path")?,
            None => Self::capture_text(&self.subst(b, idx, &json!("$DATA/work.db"), true)),
        });
        let sql = self.text(b, idx, step, "sql")?;
        let pattern = self.subst(
            b,
            idx,
            step.obj.get("rows").ok_or("sql_expect needs \"rows\"")?,
            false,
        );
        let hub_pid = idx.and_then(|i| self.hubs.get(i)).map(|h| h.pid);
        let mut deadline = hub::Deadline::new(ms(&step.obj, "within_ms", 0), hub_pid);
        loop {
            // the store's folder says when it changed (its file or its log): the watch is made before the look
            let folder = watch_near(b, &path)?;
            let db = urdr::open_readonly(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let rows = query_rows(&db, &sql).map_err(|e| format!("{sql}: {e}"))?;
            drop(db);
            let mut caps = self.caps.clone();
            match matcher::matches(&pattern, &rows, &mut caps) {
                Ok(()) => {
                    self.caps = caps;
                    return Ok(());
                }
                Err(e) => {
                    let left = deadline.left(b);
                    if left.is_zero() {
                        return Err(format!("{sql}: {e}"));
                    }
                    folder.word(b, Some(left.min(hub::SLICE)));
                }
            }
        }
    }

    /// `db_digest`: every table of a database (`path`, `$DATA/work.db`; read-only) as `{table: [rows, sha256 of its
    /// rows]}`, tables of `sqlite_master` without `sqlite_*` and without those in `except`.  With `capture` the
    /// digest is kept under that name; with `same_as` it must equal the digest kept under that name (a table that
    /// appeared, went, or changed fails, named).
    pub(super) fn db_digest(&mut self, b2: &saman::Blocking, step: &Step) -> R {
        use sha2::{Digest, Sha256};
        let idx = self.hub_index(None).ok();
        let path = PathBuf::from(match step.obj.get("path") {
            Some(_) => self.text(b2, idx, step, "path")?,
            None => Self::capture_text(&self.subst(b2, idx, &json!("$DATA/work.db"), true)),
        });
        let db = urdr::open_readonly(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let except: Vec<String> = step
            .obj
            .get("except")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let names = query_rows(
            &db,
            "select name from sqlite_master where type = 'table' and name not like 'sqlite_%' order by name",
        )
        .map_err(|e| format!("tables: {e}"))?;
        let mut digest = Map::new();
        for name in names.as_array().into_iter().flatten() {
            let name = name[0].as_str().unwrap_or_default();
            if except.iter().any(|e| e == name) {
                continue;
            }
            let rows = query_rows(&db, &format!("select * from \"{name}\" order by rowid"))
                .or_else(|_| query_rows(&db, &format!("select * from \"{name}\"")))
                .map_err(|e| format!("{name}: {e}"))?;
            let n = rows.as_array().map_or(0, Vec::len);
            let sum: String = Sha256::digest(rows.to_string().as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            digest.insert(name.to_string(), json!([n, sum]));
        }
        let digest = Value::Object(digest);
        if let Some(name) = str_of(&step.obj, "same_as") {
            let before = self
                .caps
                .0
                .get(name)
                .cloned()
                .ok_or_else(|| format!("db_digest: nothing captured as {name}"))?;
            let (b, a) = (before.as_object().unwrap(), digest.as_object().unwrap());
            let changed: Vec<&String> = b
                .keys()
                .chain(a.keys())
                .filter(|k| b.get(*k) != a.get(*k))
                .collect();
            if !changed.is_empty() {
                return Err(format!(
                    "db_digest: tables changed (name: [rows, sha256]): {changed:?}"
                ));
            }
        }
        if let Some(name) = str_of(&step.obj, "capture") {
            self.caps.0.insert(name.to_string(), digest);
        }
        Ok(())
    }
}
