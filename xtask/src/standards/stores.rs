//! The store map (`[[store]]` rows of standards.toml; docs/develop/standards/store.md, data-flow design §2): one row per
//! store, naming the tables (or graph kinds) it owns, the paths of the modules that may write them, its class, who
//! allocates its version and its restart story. The scanner's `one-writer` rule reads it: a statement that writes a
//! table, or a raw graph write of a kind, outside the store's modules is a finding, and so is a table no store names.
//! `docs/develop/store-map.md` is generated from it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

use super::Finding;

/// The classes of a store (data-flow design §2): the truth, a copy that is rebuilt from the truth, a live view.
const CLASSES: &[&str] = &["source", "derived", "live"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Store {
    pub name: String,
    /// The crate that owns the store.
    pub owner: String,
    pub class: String,
    /// The database file the store lives in, when it has one (`runtime.db`): named only by its owner (`one-door`).
    #[serde(default)]
    pub db: Option<String>,
    /// The folder of the store's files under the state folder, when its `db` is a template (`code/<id>.db`: `code`):
    /// `.join("code")` is named only by its owner (`one-door`).
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub tables: Vec<String>,
    /// Graph kinds (work.db's entities) with a lifecycle: their raw writes sit in the writer modules only.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// Paths (relative to the repository, a file or a folder) of the modules that write the store.
    pub writers: Vec<String>,
    /// Paths of the modules that create its schema (the one schema, and while migrations exist, those).
    #[serde(default)]
    pub migrations: Vec<String>,
    /// Tables the store took over and a step of its migrations drops: no store owns them, and only those modules may
    /// change their schema (the drop).
    #[serde(default)]
    pub retired: Vec<String>,
    /// The types whose fields the store keeps (docs/develop/standards/store.md, "Records"): `record-value` reads each in
    /// the owner's crate, with every type of the workspace that its fields lead to.
    #[serde(default)]
    pub records: Vec<String>,
    /// Who allocates the store's version (data-flow design §8.5).
    pub version: String,
    /// What a restart restores or ends, read from the store.
    pub restart: String,
}

/// The raw graph writers (`entity::create`, `link::add`, `EntityNew`): only these paths call them.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawGraph {
    pub writers: Vec<String>,
}

/// The stores whose folder has a number: one file gives their paths (rule `store-path`).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorePaths {
    /// The one file that builds the paths; empty: there is no such rule.
    #[serde(default)]
    pub owner: String,
    /// The database files.
    #[serde(default)]
    pub files: Vec<String>,
    /// The constants that hold such a name, as the end of a path in the code (`WORK_DB`, `SCHEMA.file`).
    #[serde(default)]
    pub names: Vec<String>,
    /// What gives the paths or the numbers of the stores, by its type and its name (`Stores::at`): only the files of
    /// `made_in` use one.
    #[serde(default)]
    pub makers: Vec<String>,
    #[serde(default)]
    pub made_in: Vec<String>,
    /// The files that give such a file name to a copy, in a folder that is not a store's.
    #[serde(default)]
    pub copies_in: Vec<String>,
    #[serde(default)]
    pub folder: Vec<StoreFolder>,
}

/// A store that is a whole folder.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreFolder {
    /// The folder's name: only the paths' owner names it.
    pub name: String,
    /// The database file in it.
    pub file: String,
    /// The file of the crate that keeps the folder: it names the database in the folder that it was given.
    pub inside: String,
}

impl StorePaths {
    /// The store's file or folder in the literal V that the file REL may not put on a path.
    pub fn literal(&self, rel: &str, v: &str) -> Option<String> {
        v.split('/')
            .map(|part| part.trim_end_matches("-wal").trim_end_matches("-shm"))
            .find(|part| {
                self.files.iter().any(|f| f == part)
                    || self
                        .folder
                        .iter()
                        .any(|f| f.name == *part || (f.file == *part && f.inside != rel))
            })
            .map(str::to_owned)
    }

    /// Whether TEXT names one of the stores at all.
    pub fn in_text(&self, text: &str) -> bool {
        !self.owner.is_empty()
            && self
                .files
                .iter()
                .chain(&self.names)
                .chain(&self.makers)
                .chain(self.folder.iter().map(|f| &f.name))
                .any(|n| text.contains(n.as_str()))
    }

    /// The maker that the path FULL names, when the file REL may not use one.
    pub fn maker(&self, rel: &str, full: &[String]) -> Option<&String> {
        if self.owner == rel || self.made_in.iter().any(|f| f == rel) {
            return None;
        }
        let last = full.get(full.len().checked_sub(2)?..)?.join("::");
        self.makers.iter().find(|m| **m == last)
    }

    /// Whether NAME, a constant as the code writes it, holds the file name of a store.
    pub fn constant(&self, name: &str) -> bool {
        self.names
            .iter()
            .any(|n| name == n || name.ends_with(&format!("::{n}")))
    }
}

impl Store {
    /// Whether the file at REL (a path relative to the repository) is one of this store's writer modules.
    pub fn writes_in(&self, rel: &str) -> bool {
        self.writers.iter().any(|w| under(rel, w))
    }

    /// Whether it is one of its schema or migration modules.
    pub fn migrates_in(&self, rel: &str) -> bool {
        self.migrations.iter().any(|w| under(rel, w))
    }
}

/// Whether the path PREFIX of a store names something that exists: a file, a folder, or (`…*`) a folder holding it.
fn exists(b: &saman::Blocking, root: &Path, prefix: &str) -> bool {
    match prefix.strip_suffix('*') {
        Some(start) => root
            .join(start)
            .parent()
            .is_some_and(|dir| eitri::fs::is_dir(b, dir)),
        None => eitri::fs::present(b, root.join(prefix)),
    }
}

/// Whether REL is the file or folder PREFIX, or inside it. A prefix ending in `*` names every path that starts with
/// the text before it (a store's schema files `schema_a.rs`, `schema_b.rs`, … as `…/schema*`).
pub fn under(rel: &str, prefix: &str) -> bool {
    if let Some(start) = prefix.strip_suffix('*') {
        return rel.starts_with(start);
    }
    rel == prefix
        || (rel.starts_with(prefix)
            && (prefix.ends_with('/') || rel[prefix.len()..].starts_with('/')))
}

/// What a SQL statement does to a table.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Class {
    /// `insert`, `replace`, `update`, `delete`.
    Row,
    /// `create table`, `alter table`, `drop table`.
    Schema,
}

/// The tables the statements in TEXT write, in order: a literal may hold several (`execute_batch`). Only text that is a
/// statement counts: it starts with the verb, and what follows the table name is what SQL has there (so a sentence
/// like "delete from the queue" is none).
pub fn sql_writes(text: &str) -> Vec<(Class, String)> {
    let mut out = Vec::new();
    for stmt in text.split(';') {
        let s = stmt
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if let Some((class, table)) = statement(&s) {
            out.push((class, table));
        }
    }
    out
}

/// The verb's table of one statement (lower case, white space collapsed), if it is a write.
fn statement(s: &str) -> Option<(Class, String)> {
    for (verb, class) in [
        ("insert or replace into ", Class::Row),
        ("insert or ignore into ", Class::Row),
        ("insert into ", Class::Row),
        ("replace into ", Class::Row),
        ("delete from ", Class::Row),
        ("update ", Class::Row),
        ("create virtual table if not exists ", Class::Schema),
        ("create virtual table ", Class::Schema),
        ("create table if not exists ", Class::Schema),
        ("create table ", Class::Schema),
        ("alter table ", Class::Schema),
        ("drop table if exists ", Class::Schema),
        ("drop table ", Class::Schema),
    ] {
        let Some(rest) = s.strip_prefix(verb) else {
            continue;
        };
        let (table, after) = table_name(rest)?;
        let after = after.trim_start();
        let tail_ok = match (class, verb) {
            (Class::Schema, _) => true,
            (_, "update ") => after.starts_with("set ") && after.contains('='),
            (_, "delete from ") => {
                after.is_empty()
                    || ["where ", "returning ", "limit ", "order by "]
                        .iter()
                        .any(|t| after.starts_with(t))
            }
            _ => {
                after.is_empty()
                    || after.starts_with('(')
                    || ["values", "select ", "default values", "on conflict"]
                        .iter()
                        .any(|t| after.starts_with(t))
            }
        };
        return tail_ok.then_some((class, table));
    }
    None
}

/// The table name at the start of REST (quotes and a schema prefix dropped) and what follows it.
fn table_name(rest: &str) -> Option<(String, &str)> {
    let end = rest
        .find(|c: char| {
            !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '"' | '`' | '[' | ']'))
        })
        .unwrap_or(rest.len());
    let (raw, after) = rest.split_at(end);
    let name = raw
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'));
    // `create table if not exists t`: the keywords are not a table
    if matches!(name, "if" | "or" | "not" | "exists") {
        return None;
    }
    let ident = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ident.then(|| (name.to_string(), after))
}

fn table_finding(message: String) -> Finding {
    Finding {
        file: "standards.toml".into(),
        line: 1,
        id: "standards".into(),
        rule: "store".into(),
        message,
        krate: None,
    }
}

/// The store map's own checks: each store is well formed, its owner is a workspace crate, its paths exist, and no table
/// or kind is named by two stores (one owner).
pub fn check(
    b: &saman::Blocking,
    root: &Path,
    stores: &[Store],
    raw: &RawGraph,
    paths: &StorePaths,
    crates: &BTreeSet<&str>,
) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut names = BTreeSet::new();
    let mut tables: BTreeMap<String, &str> = BTreeMap::new();
    let mut kinds: BTreeMap<&str, &str> = BTreeMap::new();
    for s in stores {
        if !names.insert(s.name.as_str()) {
            out.push(table_finding(format!(
                "the store `{}` is in two rows",
                s.name
            )));
        }
        if !crates.contains(s.owner.as_str()) {
            out.push(table_finding(format!(
                "store `{}`: its owner `{}` is not a workspace crate",
                s.name, s.owner
            )));
        }
        if !CLASSES.contains(&s.class.as_str()) {
            out.push(table_finding(format!(
                "store `{}`: its class `{}` is none of {}",
                s.name,
                s.class,
                CLASSES.join(", ")
            )));
        }
        if s.tables.is_empty() && s.kinds.is_empty() {
            out.push(table_finding(format!(
                "store `{}` names no table and no graph kind",
                s.name
            )));
        }
        if s.writers.is_empty() {
            out.push(table_finding(format!(
                "store `{}` names no writer module",
                s.name
            )));
        }
        for p in s.writers.iter().chain(&s.migrations) {
            if !exists(b, root, p) {
                out.push(table_finding(format!(
                    "store `{}`: the path `{p}` does not exist",
                    s.name
                )));
            }
        }
        for t in &s.tables {
            // one owner per table: the same name in two stores is allowed only when they are two databases
            let key = format!("{}\u{0}{t}", s.db.as_deref().unwrap_or_default());
            if let Some(first) = tables.insert(key, &s.name) {
                out.push(table_finding(format!(
                    "the table `{t}` is named by two stores (`{first}` and `{}`) of the same database: one owner",
                    s.name
                )));
            }
            if s.db.is_none()
                && stores
                    .iter()
                    .any(|o| o.name != s.name && o.tables.contains(t))
            {
                out.push(table_finding(format!(
                    "the table `{t}` of store `{}` is named by another store too: each names its `db`, so two databases' tables of one name are told apart",
                    s.name
                )));
            }
        }
        for t in &s.retired {
            if let Some(o) = stores.iter().find(|o| o.db == s.db && o.tables.contains(t)) {
                out.push(table_finding(format!(
                    "the table `{t}` is retired by store `{}` and owned by store `{}`: a retired table has no owner",
                    s.name, o.name
                )));
            }
        }
        for k in &s.kinds {
            if let Some(first) = kinds.insert(k, &s.name) {
                out.push(table_finding(format!(
                    "the graph kind `{k}` is named by two stores (`{first}` and `{}`): one owner",
                    s.name
                )));
            }
        }
    }
    let owner = Some(&paths.owner).filter(|o| !o.is_empty());
    for p in owner
        .into_iter()
        .chain(paths.folder.iter().map(|f| &f.inside))
        .chain(&paths.made_in)
        .chain(&paths.copies_in)
    {
        if !exists(b, root, p) {
            out.push(table_finding(format!(
                "[store_paths]: the path `{p}` does not exist"
            )));
        }
    }
    for p in &raw.writers {
        if !exists(b, root, p) {
            out.push(table_finding(format!(
                "[raw_graph]: the path `{p}` does not exist"
            )));
        }
    }
    out
}

/// `docs/develop/store-map.md`, from the store map (a registry: the page cannot drift). The Schema column is the target
/// of the database's schema chain, read from the committed dumps (`schema::targets`), never written by hand.
pub fn doc(stores: &[Store], raw: &RawGraph, targets: &BTreeMap<String, u32>) -> String {
    let mut out = String::from(
        "# The store map\n\n\
         <!-- Generated by `cargo xtask standards --write` from the `[[store]]` rows of standards.toml: do not edit. -->\n\n\
         Every piece of hub state has one store, and one module that writes it (the data-flow design; \
         [standards/store.md](standards/store.md)). `cargo xtask standards` reads a statement that writes a table outside its \
         store's writer modules, a table no store names, and a raw graph write outside the graph's writers, as findings.\n\n\
         | Store | Owner | Class | Database | Schema | Tables or graph kinds | Writers | Version | Restart |\n\
         |---|---|---|---|---|---|---|---|---|\n",
    );
    for s in stores {
        let held = s
            .tables
            .iter()
            .map(|t| format!("`{t}`"))
            .chain(s.kinds.iter().map(|k| format!("kind `{k}`")))
            .collect::<Vec<_>>()
            .join(", ");
        let writers = s
            .writers
            .iter()
            .map(|w| format!("`{w}`"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "| `{}` | `{}` | {} | {} | {} | {} | {} | {} | {} |\n",
            s.name,
            s.owner,
            s.class,
            s.db.as_deref().map_or(String::new(), |d| format!("`{d}`")),
            s.db.as_deref()
                .and_then(|d| targets.get(&super::schema::slug(d)))
                .map_or(String::new(), |v| v.to_string()),
            held,
            writers,
            s.version,
            s.restart
        ));
    }
    out.push_str(
        "\nRaw graph writes (`entity::create`, `link::add`, `EntityNew`) are made only from: ",
    );
    out.push_str(
        &raw.writers
            .iter()
            .map(|w| format!("`{w}`"))
            .collect::<Vec<_>>()
            .join(", "),
    );
    out.push_str(".\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_names_its_table() {
        let w = sql_writes("insert or replace into kv(k, v) values (?1, ?2)");
        assert_eq!(w, vec![(Class::Row, "kv".to_string())]);
        let w = sql_writes("UPDATE \"card\" SET state = ?1 WHERE id = ?2");
        assert_eq!(w, vec![(Class::Row, "card".to_string())]);
        let w = sql_writes("delete from main.job where id = ?1; delete from job_event");
        assert_eq!(
            w,
            vec![
                (Class::Row, "job".to_string()),
                (Class::Row, "job_event".to_string())
            ]
        );
        let w = sql_writes("create table if not exists meta(k text, v text)");
        assert_eq!(w, vec![(Class::Schema, "meta".to_string())]);
    }

    #[test]
    fn prose_and_reads_are_not_writes() {
        assert!(sql_writes("delete from the queue when it is old").is_empty());
        assert!(sql_writes("update the set of files").is_empty());
        assert!(sql_writes("select id from job where state = ?1").is_empty());
        assert!(!sql_writes("insert into t").is_empty());
    }

    /// [D] pure (the repository's standards.toml): the two artifact tables of `jobs.db` have one store, whose only
    /// writer is the artifact store's module (placement spec §5.2); the tables they replace are named by no store.
    #[test]
    fn only_apply_writes_the_tables() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the repository");
        let table = saman::entry(|b| super::super::table::Table::load(b, root))
            .unwrap()
            .expect("standards.toml");
        let owners = |t: &str| -> Vec<&Store> {
            table
                .store
                .iter()
                .filter(|s| s.db.as_deref() == Some("jobs.db") && s.tables.iter().any(|x| x == t))
                .collect()
        };
        for t in ["artifact", "artifact_copy"] {
            let o = owners(t);
            assert_eq!(o.len(), 1, "{t}: one store");
            assert_eq!(
                o[0].writers,
                vec!["crates/hub/leidangr/src/runners/artifact/store.rs".to_string()],
                "{t}: one writer"
            );
            assert!(
                !o[0].writes_in("crates/hub/leidangr/src/runners/queue/frames.rs"),
                "{t}: the queue's frames write nothing of it"
            );
        }
        for t in ["job_artifact", "job_presence"] {
            assert!(owners(t).is_empty(), "{t} is gone");
        }
    }

    #[test]
    fn a_path_is_under_its_prefix_by_whole_segments() {
        assert!(under("crates/hub/norn/src/a.rs", "crates/hub/norn/src"));
        assert!(under(
            "crates/hub/norn/src/a.rs",
            "crates/hub/norn/src/a.rs"
        ));
        assert!(!under("crates/hub/norn/srcx/a.rs", "crates/hub/norn/src"));
    }
}
