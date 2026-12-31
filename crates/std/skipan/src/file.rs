//! The settings files: TOML read with spans (file:line for every value), edited keeping comments, and the level
//! restrictions applied while reading and writing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use toml_edit::{Document, DocumentMut, Item, Table};

use crate::{Def, Entry, Level, Merge, Rule, Source};

/// TEXT without the entry KEY (none: there is no such entry). The comments above it and every other line stay; an
/// entry inside an inline table, or one that is a table of its own, goes as the parser removes it.
pub(crate) fn remove(text: &str, key: &str) -> villa::Result<Option<String>> {
    let broken = |e: toml_edit::TomlError| {
        villa::Error::invalid("The settings file does not parse; it was not changed.")
            .with_detail(e.to_string())
    };
    let doc = Document::parse(text).map_err(broken)?;
    let segs: Vec<&str> = key.split('.').collect();
    let Some((last, path)) = segs.split_last() else {
        return Err(villa::Error::invalid("A setting key is empty."));
    };
    let mut table: &dyn toml_edit::TableLike = doc.as_table();
    for seg in path {
        match table.get(seg).and_then(Item::as_table_like) {
            Some(t) => table = t,
            None => return Ok(None),
        }
    }
    let Some((k, item)) = table.get_key_value(last) else {
        return Ok(None);
    };
    if let (true, Some(key_at), Some(value_at)) = (item.is_value(), k.span(), item.span()) {
        let start = text[..key_at.start].rfind('\n').map_or(0, |i| i + 1);
        let end = text[value_at.end..]
            .find('\n')
            .map_or(text.len(), |i| value_at.end + i + 1);
        // the lines are the entry's own: nothing but a dotted key before it, nothing but a comment after it
        let before = &text[start..key_at.start];
        let after = text[value_at.end..end].trim();
        if !before.contains(['=', '{', ',', '[']) && (after.is_empty() || after.starts_with('#')) {
            let out = format!("{}{}", &text[..start], &text[end..]);
            Document::parse(out.as_str()).map_err(broken)?;
            return Ok(Some(out));
        }
    }
    let mut doc: DocumentMut = text.parse().map_err(broken)?;
    let mut table: &mut dyn toml_edit::TableLike = doc.as_table_mut();
    for seg in path {
        match table.get_mut(seg).and_then(Item::as_table_like_mut) {
            Some(t) => table = t,
            None => return Ok(None),
        }
    }
    table.remove(last);
    Ok(Some(doc.to_string()))
}

/// The deepest table nesting a settings file may have (the limit the old Lisp reader had).
pub(crate) const MAX_DEPTH: usize = 32;

/// The suffix of the key beside a `union` setting that drops items the lower levels joined.
pub(crate) const REMOVE_SUFFIX: &str = "-remove";

/// The 1-based line of byte OFFSET in TEXT.
fn line_of(text: &str, offset: usize) -> u32 {
    let end = offset.min(text.len());
    let n = text.as_bytes()[..end]
        .iter()
        .filter(|b| **b == b'\n')
        .count();
    u32::try_from(n + 1).unwrap_or(u32::MAX)
}

fn item_json(item: &Item, depth: usize) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err(format!("nested deeper than {MAX_DEPTH} levels"));
    }
    match item {
        Item::Value(v) => value_json(v, depth),
        Item::Table(t) => {
            let mut map = serde_json::Map::new();
            for (k, i) in t.iter() {
                map.insert(k.to_string(), item_json(i, depth + 1)?);
            }
            Ok(Value::Object(map))
        }
        Item::ArrayOfTables(a) => a
            .iter()
            .map(|t| {
                let mut map = serde_json::Map::new();
                for (k, i) in t.iter() {
                    map.insert(k.to_string(), item_json(i, depth + 2)?);
                }
                Ok(Value::Object(map))
            })
            .collect::<Result<Vec<_>, String>>()
            .map(Value::Array),
        Item::None => Err("it has no value".into()),
    }
}

fn value_json(v: &toml_edit::Value, depth: usize) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err(format!("nested deeper than {MAX_DEPTH} levels"));
    }
    match v {
        toml_edit::Value::String(s) => Ok(Value::String(s.value().clone())),
        toml_edit::Value::Integer(i) => Ok(Value::from(*i.value())),
        toml_edit::Value::Float(f) => serde_json::Number::from_f64(*f.value())
            .map(Value::Number)
            .ok_or_else(|| "a float must be finite".to_string()),
        toml_edit::Value::Boolean(b) => Ok(Value::Bool(*b.value())),
        toml_edit::Value::Datetime(d) => Ok(Value::String(d.value().to_string())),
        toml_edit::Value::Array(a) => a
            .iter()
            .map(|v| value_json(v, depth + 1))
            .collect::<Result<Vec<_>, String>>()
            .map(Value::Array),
        toml_edit::Value::InlineTable(t) => {
            let mut map = serde_json::Map::new();
            for (k, v) in t.iter() {
                map.insert(k.to_string(), value_json(v, depth + 1)?);
            }
            Ok(Value::Object(map))
        }
    }
}

fn json_toml(v: &Value) -> villa::Result<toml_edit::Value> {
    Ok(match v {
        Value::Null => return Err(villa::Error::invalid("A setting cannot hold null.")),
        Value::Bool(b) => toml_edit::Value::from(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                toml_edit::Value::from(i)
            } else if let Some(f) = n.as_f64().filter(|f| f.is_finite() && !n.is_u64()) {
                toml_edit::Value::from(f)
            } else {
                return Err(villa::Error::invalid(
                    "A number does not fit a settings file.",
                ));
            }
        }
        Value::String(s) => toml_edit::Value::from(s.as_str()),
        Value::Array(a) => {
            let mut arr = toml_edit::Array::new();
            for i in a {
                arr.push(json_toml(i)?);
            }
            toml_edit::Value::from(arr)
        }
        Value::Object(o) => {
            let mut t = toml_edit::InlineTable::new();
            for (k, i) in o {
                t.insert(k.as_str(), json_toml(i)?);
            }
            toml_edit::Value::from(t)
        }
    })
}

/// Whether RULES deny KEY at its level outright.
pub(crate) fn denied(rules: &[Rule], key: &str) -> bool {
    rules.iter().any(|r| matches!(r, Rule::Deny(k) if k == key))
}

/// Whether KEY's value names a path that leaves ROOT (after `..` and links), or ROOT is not known.
pub(crate) fn escapes(
    b: &saman::Blocking,
    rules: &[Rule],
    key: &str,
    value: &Value,
    root: Option<&Path>,
) -> bool {
    if !rules
        .iter()
        .any(|r| matches!(r, Rule::InsideProject(k) if k == key))
    {
        return false;
    }
    let Some(root) = root else {
        return true;
    };
    let paths: Vec<&str> = match value {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    !paths
        .into_iter()
        .all(|p| inside(b, root, Path::new(p)).is_some())
}

/// The real path of P, read from ROOT, when it stays inside ROOT once `..` and links are followed; none when it leaves
/// ROOT. The part of P that does not exist yet is resolved by name, since a missing name is not a link.
///
/// A file's [`Rule::InsideProject`] value was checked when the file was read. Who uses the path asks again: a link can have
/// moved since.
pub fn inside(b: &saman::Blocking, root: &Path, p: &Path) -> Option<PathBuf> {
    let root = eitri::fs::canonicalize(b, root).unwrap_or_else(|_| root.to_path_buf());
    let mut existing = root.join(p);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let base = loop {
        if let Ok(c) = eitri::fs::canonicalize(b, &existing) {
            break c;
        }
        let name = existing.components().next_back()?;
        tail.push(name.as_os_str().to_os_string());
        if !existing.pop() {
            return None;
        }
    };
    let mut at = base;
    for name in tail.into_iter().rev() {
        match name.to_str() {
            Some("..") => {
                at.pop();
            }
            Some(".") => {}
            _ => at.push(name),
        }
    }
    at.starts_with(&root).then_some(at)
}

/// TEXT, a TOML document, as one JSON object (tables nest as objects, keys come back sorted): for a data file the
/// owner reads whole, such as the hub's shipped defaults.
pub fn parse_toml(text: &str) -> villa::Result<Value> {
    let doc = Document::parse(text).map_err(|e| {
        let line = e.span().map_or(1, |s| line_of(text, s.start));
        villa::Error::invalid(format!("The TOML text does not parse (line {line})."))
            .with_detail(e.message().to_string())
    })?;
    item_json(&Item::Table(doc.as_table().clone()), 0)
        .map_err(|m| villa::Error::invalid("The TOML text is not usable.").with_detail(m))
}

/// What one file holds.
pub(crate) struct Parsed {
    pub entries: BTreeMap<String, Entry>,
    pub problems: Vec<String>,
    /// Keys whose entry was refused (not restricted), each with its problem: a `LastGood` setting keeps its previous
    /// entry.
    pub bad: BTreeMap<String, String>,
    /// The line of each bad key's entry.
    pub lines: BTreeMap<String, u32>,
}

struct Reader<'a> {
    defs: &'a BTreeMap<String, Def>,
    level: Level,
    path: &'a Path,
    text: &'a str,
    rules: &'a [Rule],
    root: Option<&'a Path>,
    lenient: bool,
    out: Parsed,
    removes: BTreeMap<String, (Vec<Value>, u32)>,
}

impl Reader<'_> {
    fn problem(&mut self, line: u32, message: String) {
        self.out
            .problems
            .push(format!("{}:{line}: {message}", self.path.display()));
    }

    /// The entry of KEY is refused: one problem, and KEY is one of the bad ones.
    fn refuse(&mut self, key: &str, line: u32, message: String) {
        let problem = format!("{}:{line}: {message}", self.path.display());
        self.out.problems.push(problem.clone());
        self.out.bad.insert(key.to_string(), problem);
        self.out.lines.insert(key.to_string(), line);
    }

    fn walk(&mut self, b: &saman::Blocking, table: &Table, prefix: &str, depth: usize) {
        for (name, item) in table.iter() {
            let key = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}.{name}")
            };
            let line = table
                .key(name)
                .and_then(|k| k.span())
                .map_or(1, |s| line_of(self.text, s.start));
            if depth > MAX_DEPTH {
                self.problem(
                    line,
                    format!("`{key}` is nested deeper than {MAX_DEPTH} levels"),
                );
                continue;
            }
            let defs = self.defs;
            if let Some(def) = defs.get(&key) {
                self.accept(b, &key, def, item, line);
                continue;
            }
            if let Some(base) = key.strip_suffix(REMOVE_SUFFIX)
                && defs.get(base).is_some_and(|d| d.merge == Merge::Union)
            {
                self.remove(base, item, line);
                continue;
            }
            match item {
                Item::Table(t) => self.walk(b, t, &key, depth + 1),
                _ if self.lenient => {}
                _ => self.problem(line, format!("there is no setting `{key}`")),
            }
        }
    }

    fn accept(&mut self, b: &saman::Blocking, key: &str, def: &Def, item: &Item, line: u32) {
        if denied(self.rules, key) {
            self.problem(
                line,
                format!(
                    "`{key}` may not be set at the {} level; skipped",
                    self.level
                ),
            );
            return;
        }
        let json = match item_json(item, 0) {
            Ok(j) => j,
            Err(m) => {
                self.refuse(
                    key,
                    line,
                    format!("the value of `{key}` is not usable: {m}"),
                );
                return;
            }
        };
        let Some(value) = def.fit(&json) else {
            self.refuse(
                key,
                line,
                format!("the value of `{key}` does not fit its kind"),
            );
            return;
        };
        if let Err(e) = def.decode(&value) {
            self.refuse(key, line, format!("the value of `{key}` was refused: {e}"));
            return;
        }
        if escapes(b, self.rules, key, &value, self.root) {
            self.problem(
                line,
                format!("`{key}` names a path outside the project; skipped"),
            );
            return;
        }
        self.out.entries.insert(
            key.to_string(),
            Entry {
                value,
                source: Source::File {
                    path: self.path.to_path_buf(),
                    line,
                },
                remove: Vec::new(),
            },
        );
    }

    fn remove(&mut self, base: &str, item: &Item, line: u32) {
        match item_json(item, 0) {
            Ok(Value::Array(a)) => {
                self.removes.insert(base.to_string(), (a, line));
            }
            _ => self.problem(line, format!("`{base}{REMOVE_SUFFIX}` must be a list")),
        }
    }
}

/// What [`read`] reads: TEXT (the file at PATH, holding LEVEL) against the definitions DEFS.
pub(crate) struct Input<'a> {
    pub defs: &'a BTreeMap<String, Def>,
    pub level: Level,
    pub path: &'a Path,
    pub text: &'a str,
    pub rules: &'a [Rule],
    pub root: Option<&'a Path>,
    pub lenient: bool,
}

/// Read the file INPUT names as settings. An error is a file that does not parse, as one problem.
pub(crate) fn read(b: &saman::Blocking, input: Input<'_>) -> Result<Parsed, String> {
    let Input {
        defs,
        level,
        path,
        text,
        rules,
        root,
        lenient,
    } = input;
    let doc = Document::parse(text).map_err(|e| {
        let line = e.span().map_or(1, |s| line_of(text, s.start));
        format!("{}:{line}: {}", path.display(), e.message())
    })?;
    let mut r = Reader {
        defs,
        level,
        path,
        text,
        rules,
        root,
        lenient,
        out: Parsed {
            entries: BTreeMap::new(),
            problems: Vec::new(),
            bad: BTreeMap::new(),
            lines: BTreeMap::new(),
        },
        removes: BTreeMap::new(),
    };
    r.walk(b, doc.as_table(), "", 0);
    let removes = std::mem::take(&mut r.removes);
    let mut out = r.out;
    for (base, (items, line)) in removes {
        out.entries
            .entry(base)
            .or_insert_with(|| Entry {
                value: Value::Array(Vec::new()),
                source: Source::File {
                    path: path.to_path_buf(),
                    line,
                },
                remove: Vec::new(),
            })
            .remove = items;
    }
    Ok(out)
}

/// TEXT with KEY (a dotted path) set to VALUE. Comments, order and the other keys stay; a replaced value keeps the
/// comment after it.
pub(crate) fn edit(text: &str, key: &str, value: &Value) -> villa::Result<String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
        villa::Error::invalid("The settings file does not parse; it was not changed.")
            .with_detail(e.to_string())
    })?;
    let mut segs: Vec<&str> = key.split('.').collect();
    let Some(last) = segs.pop() else {
        return Err(villa::Error::invalid("A setting key is empty."));
    };
    let mut table: &mut Table = doc.as_table_mut();
    for seg in segs {
        let item = table.entry(seg).or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        });
        match item {
            Item::Table(t) => table = t,
            _ => {
                return Err(villa::Error::conflict(format!(
                    "`{seg}` in the settings file is a value, not a table: `{key}` cannot go inside it."
                )));
            }
        }
    }
    let mut new = json_toml(value)?;
    match table.get_mut(last) {
        Some(item) => {
            if let Item::Value(old) = item {
                *new.decor_mut() = old.decor().clone();
            }
            *item = Item::Value(new);
        }
        None => {
            table.insert(last, Item::Value(new));
        }
    }
    Ok(doc.to_string())
}

/// A settings file the stack reads and writes.
#[derive(Clone)]
pub(crate) struct FileSpec {
    pub path: PathBuf,
    /// The project root, for a project level's `InsideProject` rules.
    pub root: Option<PathBuf>,
}
