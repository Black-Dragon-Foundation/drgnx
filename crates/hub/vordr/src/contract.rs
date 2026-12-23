//! The install contract (update design, rule 1: "a release builds the next release"): the stage that builds an install
//! uses only the pack features that the previous release's runner and hub know. [`schema`] is what this reader knows (its
//! format, the keys of each table, the row parsers, the built-in presets, the placeholders); `ratatoskr jobs pack schema`
//! prints it. A project keeps the previous release's schema as a file, and [`install_contract`] names each feature that
//! the install stage, or a stage, artifact, toolchain or cache it reaches, uses and that file does not hold. Pure: it
//! reads text, never a file.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use toml_edit::{Document, Item, TableLike, Value};

use crate::jobs;

/// What one release's pack reader knows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackSchema {
    /// The newest format (`jobs = N`) it reads.
    pub version: i64,
    /// The keys of the pack's top level.
    pub top: Vec<String>,
    /// The keys of a `[[stage]]` (and of `[defaults]`).
    pub stage: Vec<String>,
    /// The keys of an `[[artifact]]`.
    pub artifact: Vec<String>,
    /// The keys of a `[toolchains.NAME]`.
    pub toolchain: Vec<String>,
    /// The keys of a `[caches.NAME]`.
    pub cache: Vec<String>,
    /// The row parsers (`parser = "NAME"` or `"NAME:…"`).
    pub parsers: Vec<String>,
    /// The built-in presets (`preset = "NAME"`).
    pub presets: Vec<String>,
    /// The placeholder words (`{NAME}`, `{NAME:…}`).
    pub placeholders: Vec<String>,
}

/// The words of W, each once, in their first order.
fn words(w: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for x in w {
        if !out.iter().any(|o| o == x) {
            out.push((*x).to_string());
        }
    }
    out
}

/// What this reader knows: the lists `jobs::load` checks a pack against, so the schema and the reader never differ.
pub fn schema() -> PackSchema {
    let fields = jobs::entry_fields();
    PackSchema {
        version: jobs::VERSION,
        top: words(jobs::TOP),
        stage: words(&[fields.as_slice(), jobs::STAGE_ONLY, jobs::ENTRY_EXTRA].concat()),
        artifact: words(&[fields.as_slice(), jobs::ARTIFACT_ONLY, jobs::ENTRY_EXTRA].concat()),
        toolchain: words(jobs::TOOLCHAIN),
        cache: words(jobs::CACHE),
        parsers: words(&jobs::PARSERS),
        presets: crate::preset::builtin_names().map(String::from).collect(),
        placeholders: words(&[jobs::PLACEHOLDERS, jobs::NAMED_PLACEHOLDERS].concat()),
    }
}

/// What the install stage reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Stage,
    Artifact,
    Toolchain,
    Cache,
}

impl Kind {
    fn what(self) -> &'static str {
        match self {
            Kind::Stage => "the stage",
            Kind::Artifact => "the artifact",
            Kind::Toolchain => "the toolchain",
            Kind::Cache => "the cache",
        }
    }
}

/// Every string in ITEM, at any depth.
fn strings<'a>(item: &'a Item, out: &mut Vec<&'a str>) {
    fn value<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
        match v {
            Value::String(s) => out.push(s.value()),
            Value::Array(a) => a.iter().for_each(|x| value(x, out)),
            Value::InlineTable(t) => t.iter().for_each(|(_, x)| value(x, out)),
            _ => {}
        }
    }
    match item {
        Item::Value(v) => value(v, out),
        Item::Table(t) => t.iter().for_each(|(_, x)| strings(x, out)),
        Item::ArrayOfTables(a) => a
            .iter()
            .for_each(|t| t.iter().for_each(|(_, x)| strings(x, out))),
        Item::None => {}
    }
}

/// The strings of the list at KEY of T (none when T has no such list).
fn list<'a>(t: &'a dyn TableLike, key: &str) -> Vec<&'a str> {
    t.get(key)
        .and_then(Item::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// The keys whose strings the reader expands as placeholders (jobs.rs: `run`, `steps`, `dir` and `env`); a `{word}` in
/// any other key (`select = "args:--arch={name}"`) is text, not a placeholder.
const EXPANDED: [&str; 4] = ["run", "steps", "dir", "env"];

/// The `[[KEY]]` entry of ROOT whose `name` is NAME.
fn entry<'a>(root: &'a toml_edit::Table, key: &str, name: &str) -> Option<&'a dyn TableLike> {
    root.get(key)?
        .as_array_of_tables()?
        .iter()
        .find(|t| t.get("name").and_then(Item::as_str) == Some(name))
        .map(|t| t as &dyn TableLike)
}

/// The `[KEY.NAME]` table of ROOT.
fn named<'a>(root: &'a toml_edit::Table, key: &str, name: &str) -> Option<&'a dyn TableLike> {
    root.get(key)?.as_table_like()?.get(name)?.as_table_like()
}

/// The features that the stage STAGE of the pack TEXT, and everything it reaches (the stages it needs, the artifacts it
/// uses and theirs, their toolchains and caches, `[defaults]`), use and that PRIOR does not know: one text for each, empty
/// when the stage keeps to PRIOR. A name the pack does not define is the pack lint's to refuse, not this check's.
pub fn install_contract(text: &str, stage: &str, prior: &PackSchema) -> Vec<String> {
    let doc = match Document::parse(text.to_string()) {
        Ok(d) => d,
        Err(e) => return vec![format!("the pack does not read: {}", e.message())],
    };
    let root = doc.as_table();
    let has = |list: &[String], w: &str| list.iter().any(|x| x == w);
    let mut out: Vec<String> = vec![];
    if let Some(v) = root.get("jobs").and_then(Item::as_integer)
        && v > prior.version
    {
        out.push(format!(
            "the pack names format {v}; the previous release reads formats up to {}",
            prior.version
        ));
    }
    if entry(root, "stage", stage).is_none() {
        out.push(format!("the pack has no stage `{stage}`"));
        return out;
    }
    let placeholders = |what: &str, item: &Item, out: &mut Vec<String>| {
        let mut all = vec![];
        strings(item, &mut all);
        for s in all {
            for n in forseti::placeholder::names(s) {
                let head = n.split([':', '.']).next().unwrap_or(n);
                if !has(&prior.placeholders, head) {
                    out.push(format!(
                        "{what}: the placeholder `{{{n}}}` is unknown to the previous release"
                    ));
                }
            }
        }
    };
    let mut todo = vec![(Kind::Stage, stage.to_string())];
    let mut seen = BTreeSet::new();
    while let Some((kind, name)) = todo.pop() {
        if !seen.insert((kind, name.clone())) {
            continue;
        }
        let (table, keys) = match kind {
            Kind::Stage => (entry(root, "stage", &name), &prior.stage),
            Kind::Artifact => (entry(root, "artifact", &name), &prior.artifact),
            Kind::Toolchain => (named(root, "toolchains", &name), &prior.toolchain),
            Kind::Cache => (named(root, "caches", &name), &prior.cache),
        };
        let Some(t) = table else {
            continue;
        };
        let what = format!("{} `{name}`", kind.what());
        for (k, item) in t.iter() {
            if !has(keys, k) {
                out.push(format!(
                    "{what}: the key `{k}` is unknown to the previous release"
                ));
            }
            if EXPANDED.contains(&k) {
                placeholders(&what, item, &mut out);
            }
        }
        match kind {
            Kind::Stage | Kind::Artifact => {
                if let Some(p) = t.get("parser").and_then(Item::as_str) {
                    let head = p.split(':').next().unwrap_or(p);
                    if !has(&prior.parsers, head) {
                        out.push(format!(
                            "{what}: the row parser `{head}` is unknown to the previous release"
                        ));
                    }
                }
                if let Some(p) = t.get("preset").and_then(Item::as_str)
                    && !has(&prior.presets, p)
                {
                    out.push(format!(
                        "{what}: the preset `{p}` is unknown to the previous release"
                    ));
                }
                for n in list(t, "needs").into_iter().chain(list(t, "after")) {
                    todo.push((Kind::Stage, n.to_string()));
                }
                let uses = t.get("uses").and_then(Item::as_array);
                for u in uses.into_iter().flat_map(|a| a.iter()) {
                    if let Some(a) = u
                        .as_inline_table()
                        .and_then(|i| i.get("artifact"))
                        .and_then(Value::as_str)
                    {
                        todo.push((Kind::Artifact, a.to_string()));
                    }
                }
                if let Some(tc) = t.get("toolchain").and_then(Item::as_str) {
                    todo.push((Kind::Toolchain, tc.to_string()));
                }
                for c in list(t, "caches") {
                    todo.push((Kind::Cache, c.to_string()));
                }
            }
            Kind::Toolchain => {
                if let Some(a) = t
                    .get("image")
                    .and_then(Item::as_table_like)
                    .and_then(|i| i.get("artifact"))
                    .and_then(Item::as_str)
                {
                    todo.push((Kind::Artifact, a.to_string()));
                }
            }
            Kind::Cache => {}
        }
    }
    // `[defaults]` fills the fields of every stage, the install stage's too
    if let Some(t) = root.get("defaults").and_then(Item::as_table_like) {
        for (k, _) in t.iter() {
            if !has(&prior.stage, k) {
                out.push(format!(
                    "`[defaults]`: the key `{k}` is unknown to the previous release"
                ));
            }
        }
        for k in EXPANDED {
            if let Some(item) = t.get(k) {
                placeholders("`[defaults]`", item, &mut out);
            }
        }
    }
    out.dedup();
    out
}

#[cfg(test)]
mod tests;
