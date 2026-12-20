//! The Search view's recent and saved searches, per project root: the hub's state (`<state>/hub/search/<key>.json`),
//! and the project's shared ones in `.drgnx/searches.toml` (`schema = 1`, one `[[search]]` table each), read as data
//! only (nothing is evaluated).

use runstav::methods::search::{FindQuery, SavedSearch, ScopeKind, SearchScope, SearchSpec};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use stund::Instant; // the hub clock's (`crate::clock::now`)
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table};

/// How many recent searches a project keeps.
pub const RECENT_MAX: usize = 50;
/// How long a search must stand before it is recorded: the Search view's typing delay.
pub const PAUSE: Duration = Duration::from_millis(250);
/// The project's shared searches, relative to its root.
pub const PROJECT_FILE: &str = ".drgnx/searches.toml";
/// The project file's format this hub reads and writes.
const SCHEMA: i64 = 1;
/// How many projects stay in memory; past it, those with no search waiting are dropped (they are on disk).
const PROJECTS_MAX: usize = 64;

/// What the hub keeps of one project.
#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
struct Stored {
    #[serde(default)]
    recent: Vec<SearchSpec>,
    #[serde(default)]
    saved: Vec<Kept>,
}

/// One of the hub's saved searches.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
struct Kept {
    name: String,
    search: SearchSpec,
    #[serde(default)]
    pinned: bool,
}

/// One project in memory: what is stored, and each view's latest search, not yet recorded.
#[derive(Default)]
struct Project {
    stored: Stored,
    pending: HashMap<String, Pending>,
}

/// A view's latest search, waiting out the typing delay: it is recorded once it has stood for [`PAUSE`].
struct Pending {
    spec: SearchSpec,
    /// When it was offered: the [`PAUSE`] counts from here.
    at: stund::Pace,
}

impl Project {
    /// Record every waiting search that stood for [`PAUSE`] by NOW; whether the recent list changed (a search recorded
    /// again while it is the newest does not change it).
    fn commit_due(&mut self, now: Instant) -> bool {
        let due: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, p)| p.at.ready(now, PAUSE))
            .map(|(view, _)| view.clone())
            .collect();
        let mut due: Vec<Pending> = due
            .iter()
            .filter_map(|view| self.pending.remove(view))
            .collect();
        if due.is_empty() {
            return false;
        }
        due.sort_by_key(|p| p.at.last());
        let before = self.stored.recent.clone();
        for p in &due {
            self.stored.recent.retain(|s| *s != p.spec);
            self.stored.recent.insert(0, p.spec.clone());
        }
        self.stored.recent.truncate(RECENT_MAX);
        self.stored.recent != before
    }
}

/// Why sharing a saved search did not write.
#[derive(Debug, PartialEq)]
pub enum ShareError {
    /// No saved search of that name.
    NoSuch,
    /// The project's file holds something the reader refused; the user fixes it first.
    Refused(String),
    Io(String),
}

impl std::fmt::Display for ShareError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ShareError::NoSuch => f.write_str("no saved search of that name"),
            ShareError::Refused(why) => write!(f, "{PROJECT_FILE} was not read: {why}"),
            ShareError::Io(e) => f.write_str(e),
        }
    }
}

/// The recent and saved searches of every project the hub was asked about, kept under DIR.
pub struct Saved {
    dir: PathBuf,
    projects: Mutex<HashMap<PathBuf, Project>>,
    /// Held by a flush while it writes.
    flushing: saman::Serial,
}

impl Saved {
    /// Searches stored under DIR (`<state>/hub/search`).
    pub fn new(dir: PathBuf) -> Saved {
        Saved {
            dir,
            projects: Mutex::default(),
            flushing: saman::Serial::new(),
        }
    }

    /// ROOT's file under the hub's folder: a digest of the root's path names it.
    fn file(&self, root: &Path) -> PathBuf {
        let digest = Sha256::digest(root.as_os_str().as_bytes());
        let key: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        self.dir.join(format!("{key}.json"))
    }

    /// F on ROOT's project, read from disk the first time; what it stored is written back when F says it changed.
    fn with<R>(
        &self,
        b: &saman::Blocking,
        root: &Path,
        f: impl FnOnce(&mut Project) -> (R, bool),
    ) -> std::io::Result<R> {
        let (r, body) = self.with_body(b, root, f)?;
        if let Some(body) = body {
            self.write(b, root, &body)?;
        }
        Ok(r)
    }

    /// ROOT's stored searches written as BODY.
    fn write(&self, b: &saman::Blocking, root: &Path, body: &[u8]) -> std::io::Result<()> {
        eitri::fs::create_dir_all(b, &self.dir)?;
        write_atomic(b, &self.file(root), body, 0o600)
    }

    /// F on ROOT's project, read from disk the first time, and what it stored as the file's body when F says it changed
    /// (not written).
    fn with_body<R>(
        &self,
        b2: &saman::Blocking,
        root: &Path,
        f: impl FnOnce(&mut Project) -> (R, bool),
    ) -> std::io::Result<(R, Option<Vec<u8>>)> {
        let mut map = saman::lock(&self.projects);
        while !map.contains_key(root) {
            // the file is read outside the lock; a project made meanwhile by another caller is kept
            drop(map);
            let stored = eitri::fs::read(b2, self.file(root))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            map = saman::lock(&self.projects);
            if map.contains_key(root) {
                break;
            }
            if map.len() >= PROJECTS_MAX {
                map.retain(|_, p| !p.pending.is_empty());
            }
            map.insert(
                root.to_path_buf(),
                Project {
                    stored,
                    pending: HashMap::new(),
                },
            );
        }
        let p = map.get_mut(root).expect("inserted above");
        let (r, changed) = f(p);
        let body = if changed {
            Some(serde_json::to_vec(&p.stored).map_err(std::io::Error::other)?)
        } else {
            None
        };
        Ok((r, body))
    }

    /// VIEW searched ROOT for SPEC at AT. The view's previous search is recorded if it stood for [`PAUSE`] or more;
    /// SPEC waits until it has (an empty search is never recorded). The files of File and Open are not kept. Nothing
    /// is written here (a search's path): true when the recent list changed and [`Saved::flush`] is due.
    pub fn offer(
        &self,
        b: &saman::Blocking,
        root: &Path,
        view: &str,
        mut spec: SearchSpec,
        at: Instant,
    ) -> bool {
        if let Some(scope) = spec.scope.as_mut() {
            scope.files = None;
        }
        self.with_body(b, root, |p| {
            let changed = p.commit_due(at);
            p.pending.remove(view);
            if !spec.query.typed().trim().is_empty() {
                p.pending.insert(
                    view.to_owned(),
                    Pending {
                        spec,
                        at: stund::Pace::sent_at(at),
                    },
                );
            }
            ((), changed)
        })
        .is_ok_and(|(_, body)| body.is_some())
    }

    /// Write ROOT's searches as they are now. One flush at a time: a later one writes what is newer.
    pub fn flush(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<()> {
        let _turn = self.flushing.enter(b);
        let ((), body) = self.with_body(b, root, |_| ((), true))?;
        match body {
            Some(body) => self.write(b, root, &body),
            None => Ok(()),
        }
    }

    /// ROOT's recent searches at NOW, newest first.
    pub fn recent(&self, b: &saman::Blocking, root: &Path, now: Instant) -> Vec<SearchSpec> {
        self.with(b, root, |p| {
            let changed = p.commit_due(now);
            (p.stored.recent.clone(), changed)
        })
        .unwrap_or_default()
    }

    /// ROOT's saved searches, the hub's then the project's, and the forms of the project's file that were refused.
    /// A hub search the user shared is listed once, as the hub's (its pin is the user's), marked shared.
    pub fn list(&self, b: &saman::Blocking, root: &Path) -> (Vec<SavedSearch>, Vec<String>) {
        let (project, problems) = match eitri::fs::read(b, root.join(PROJECT_FILE)) {
            Ok(bytes) => read_project(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), Vec::new()),
            Err(e) => (Vec::new(), vec![format!("{PROJECT_FILE}: {e}")]),
        };
        let mine = self
            .with(b, root, |p| (p.stored.saved.clone(), false))
            .unwrap_or_default();
        let mut out: Vec<SavedSearch> = mine
            .iter()
            .map(|k| SavedSearch {
                name: k.name.clone(),
                search: k.search.clone(),
                pinned: k.pinned,
                project: false,
                shared: project.iter().any(|(n, _)| *n == k.name),
            })
            .collect();
        out.extend(
            project
                .into_iter()
                .filter(|(n, _)| !mine.iter().any(|k| k.name == *n))
                .map(|(name, search)| SavedSearch {
                    name,
                    search,
                    pinned: false,
                    project: true,
                    shared: false,
                }),
        );
        (out, problems)
    }

    /// Save SEARCH as NAME in ROOT, replacing one of that name.
    pub fn put(
        &self,
        b: &saman::Blocking,
        root: &Path,
        name: &str,
        mut search: SearchSpec,
        pinned: bool,
    ) -> std::io::Result<()> {
        if let Some(scope) = search.scope.as_mut() {
            scope.files = None;
        }
        self.with(b, root, |p| {
            let kept = Kept {
                name: name.to_owned(),
                search,
                pinned,
            };
            match p.stored.saved.iter_mut().find(|k| k.name == name) {
                Some(k) => *k = kept,
                None => p.stored.saved.push(kept),
            }
            ((), true)
        })
    }

    /// Delete ROOT's saved search NAME; false when there is none.
    pub fn delete(&self, b: &saman::Blocking, root: &Path, name: &str) -> std::io::Result<bool> {
        self.with(b, root, |p| {
            let before = p.stored.saved.len();
            p.stored.saved.retain(|k| k.name != name);
            let gone = p.stored.saved.len() != before;
            (gone, gone)
        })
    }

    /// Write ROOT's saved search NAME into the project's file, atomically: a `[[search]]` row of that name is replaced
    /// where it stands, else the row is appended; the comments and the other rows stay as they were.
    pub fn share(
        &self,
        b2: &saman::Blocking,
        root: &Path,
        name: &str,
    ) -> Result<PathBuf, ShareError> {
        let io = |e: std::io::Error| ShareError::Io(e.to_string());
        let kept = self
            .with(b2, root, |p| {
                (
                    p.stored.saved.iter().find(|k| k.name == name).cloned(),
                    false,
                )
            })
            .map_err(io)?
            .ok_or(ShareError::NoSuch)?;
        let path = root.join(PROJECT_FILE);
        let (old, mode) = match eitri::fs::read(b2, &path) {
            Ok(b) => {
                use std::os::unix::fs::PermissionsExt;
                let mode = eitri::fs::metadata(b2, &path)
                    .map_err(io)?
                    .permissions()
                    .mode()
                    & 0o7777;
                (b, mode)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), 0o644),
            Err(e) => return Err(io(e)),
        };
        let mut doc = parse_doc(&old).map_err(ShareError::Refused)?;
        check_top(&doc).map_err(ShareError::Refused)?;
        if old.iter().all(u8::is_ascii_whitespace) {
            doc["schema"] = toml_edit::value(SCHEMA);
        }
        let row = search_row(name, &kept.search);
        if doc.get("search").is_none() {
            doc["search"] = Item::ArrayOfTables(ArrayOfTables::new());
        }
        let rows = doc["search"]
            .as_array_of_tables_mut()
            .ok_or_else(|| ShareError::Refused("search is a list of `[[search]]` tables".into()))?;
        let at = rows
            .iter()
            .position(|t| t.get("name").and_then(Item::as_str) == Some(name));
        match at.and_then(|i| rows.get_mut(i)) {
            Some(found) => *found = row,
            None => rows.push(row),
        }
        let new = doc.to_string();
        eitri::fs::create_dir_all(b2, path.parent().expect("a file under .drgnx")).map_err(io)?;
        write_atomic(b2, &path, new.as_bytes(), mode).map_err(io)?;
        Ok(path)
    }
}

/// BODY to PATH whole or not at all: a temporary file beside it with MODE, synced, then renamed over it.
fn write_atomic(b: &saman::Blocking, path: &Path, body: &[u8], mode: u32) -> std::io::Result<()> {
    eitri::fs::write_mode(b, path, body, mode)
}

/// The file's text as a TOML document.
fn parse_doc(text: &[u8]) -> Result<DocumentMut, String> {
    let text = std::str::from_utf8(text).map_err(|e| e.to_string())?;
    text.parse::<DocumentMut>().map_err(|e| e.to_string())
}

/// The file's top level: `schema` (1, when present) and `search` (the `[[search]]` rows); any other key is refused.
fn check_top(doc: &DocumentMut) -> Result<(), String> {
    for (key, item) in doc.iter() {
        match key {
            "schema" if item.as_integer() != Some(SCHEMA) => {
                return Err(format!(
                    "schema {}: this hub reads schema {SCHEMA}",
                    item.as_integer()
                        .map_or_else(|| "?".to_owned(), |n| n.to_string())
                ));
            }
            "schema" => {}
            "search" if item.as_array_of_tables().is_none() => {
                return Err("search is a list of `[[search]]` tables".into());
            }
            "search" => {}
            other => return Err(format!("unknown key {other}")),
        }
    }
    Ok(())
}

/// The searches a project's file holds, and a message for each search refused (a file that is not TOML, is of
/// another schema or has a key of its own is refused whole, with one message).
pub fn read_project(text: &[u8]) -> (Vec<(String, SearchSpec)>, Vec<String>) {
    let doc = match parse_doc(text) {
        Ok(d) => d,
        Err(why) => return (Vec::new(), vec![format!("{PROJECT_FILE}: {why}")]),
    };
    if let Err(why) = check_top(&doc) {
        return (Vec::new(), vec![format!("{PROJECT_FILE}: {why}")]);
    }
    let mut got = Vec::new();
    let mut problems = Vec::new();
    if let Some(rows) = doc.get("search").and_then(Item::as_array_of_tables) {
        for (i, row) in rows.iter().enumerate() {
            match parse_search(row) {
                Ok(s) => got.push(s),
                Err(why) => problems.push(format!("{PROJECT_FILE}, search {}: {why}", i + 1)),
            }
        }
    }
    (got, problems)
}

/// A boolean.
fn flag(key: &str, v: &Item) -> Result<bool, String> {
    v.as_bool()
        .ok_or_else(|| format!("{key} takes true or false"))
}

fn string(key: &str, v: &Item) -> Result<String, String> {
    v.as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{key} takes a string"))
}

/// Globs: a string or a list of strings.
fn strings(key: &str, v: &Item) -> Result<Vec<String>, String> {
    if let Some(s) = v.as_str() {
        return Ok(vec![s.to_owned()]);
    }
    let wrong = || format!("{key} takes a string or a list of strings");
    let list = v.as_array().ok_or_else(wrong)?;
    list.iter()
        .map(|i| i.as_str().map(str::to_owned).ok_or_else(wrong))
        .collect()
}

/// One `[[search]]` row: the keys below.
fn parse_search(row: &Table) -> Result<(String, SearchSpec), String> {
    let (mut name, mut mode, mut query) = (None, "text".to_owned(), None);
    let (mut case, mut word, mut regexp, mut lang) = (None, None, None, None);
    let mut spec = SearchSpec {
        query: FindQuery::Meaning {
            question: String::new(),
        },
        replace: None,
        scope: None,
        include: None,
        exclude: None,
    };
    let (mut kind, mut base, mut changed_lines) = (None, None, None);
    for (key, v) in row.iter() {
        match key {
            "name" => name = Some(string(key, v)?),
            "mode" => mode = string(key, v)?,
            "query" => query = Some(string(key, v)?),
            "case" => case = Some(flag(key, v)?),
            "word" => word = Some(flag(key, v)?),
            "regexp" => regexp = Some(flag(key, v)?),
            "lang" => lang = Some(string(key, v)?),
            "replace" => spec.replace = Some(string(key, v)?),
            "scope" => {
                kind = Some(match string(key, v)?.as_str() {
                    "project" => ScopeKind::Project,
                    "file" => ScopeKind::File,
                    "open" => ScopeKind::Open,
                    "changed" => ScopeKind::Changed,
                    "staged" => ScopeKind::Staged,
                    "branch" => ScopeKind::Branch,
                    other => return Err(format!("no scope {other}")),
                })
            }
            "base" => base = Some(string(key, v)?),
            "changed_lines" => changed_lines = Some(flag(key, v)?),
            "include" => spec.include = Some(strings(key, v)?),
            "exclude" => spec.exclude = Some(strings(key, v)?),
            other => return Err(format!("unknown key {other}")),
        }
    }
    let name = name.ok_or("no name")?;
    if lang.is_some() && mode != "pattern" {
        return Err("lang is a pattern search's".into());
    }
    let query = query.ok_or("no query")?;
    spec.query = match mode.as_str() {
        "text" => FindQuery::Text {
            text: query,
            case,
            word,
            regexp,
        },
        "symbol" if word.is_none() && regexp.is_none() => FindQuery::Symbol {
            name: query,
            case,
            kinds: None,
        },
        "meaning" if case.is_none() && word.is_none() && regexp.is_none() => {
            FindQuery::Meaning { question: query }
        }
        "pattern" if case.is_none() && word.is_none() && regexp.is_none() => FindQuery::Pattern {
            pattern: query,
            lang: lang.take(),
        },
        "symbol" | "meaning" | "pattern" => {
            return Err(format!("a {mode} search takes no such toggle"));
        }
        other => return Err(format!("no mode {other}")),
    };
    if kind.is_some() || base.is_some() || changed_lines.is_some() {
        spec.scope = Some(SearchScope {
            kind: kind.ok_or("base and changed_lines need a scope")?,
            base,
            changed_lines,
            files: None,
        });
    }
    Ok((name, spec))
}

/// Set KEY to V when it is given.
fn set_flag(row: &mut Table, key: &str, v: Option<bool>) {
    if let Some(v) = v {
        row[key] = toml_edit::value(v);
    }
}

/// NAME and SPEC as the `[[search]]` row `.drgnx/searches.toml` holds.
fn search_row(name: &str, spec: &SearchSpec) -> Table {
    let mut row = Table::new();
    row["name"] = toml_edit::value(name);
    match &spec.query {
        FindQuery::Text {
            text,
            case,
            word,
            regexp,
        } => {
            row["mode"] = toml_edit::value("text");
            row["query"] = toml_edit::value(text.as_str());
            set_flag(&mut row, "case", *case);
            set_flag(&mut row, "word", *word);
            set_flag(&mut row, "regexp", *regexp);
        }
        // the kind chips are the view's filter of the moment: a saved search keeps the name and its case
        FindQuery::Symbol { name, case, .. } => {
            row["mode"] = toml_edit::value("symbol");
            row["query"] = toml_edit::value(name.as_str());
            set_flag(&mut row, "case", *case);
        }
        FindQuery::Meaning { question } => {
            row["mode"] = toml_edit::value("meaning");
            row["query"] = toml_edit::value(question.as_str());
        }
        FindQuery::Pattern { pattern, lang } => {
            row["mode"] = toml_edit::value("pattern");
            row["query"] = toml_edit::value(pattern.as_str());
            if let Some(l) = lang {
                row["lang"] = toml_edit::value(l.as_str());
            }
        }
    }
    if let Some(r) = &spec.replace {
        row["replace"] = toml_edit::value(r.as_str());
    }
    if let Some(s) = &spec.scope {
        let kind = match s.kind {
            ScopeKind::Project => "project",
            ScopeKind::File => "file",
            ScopeKind::Open => "open",
            ScopeKind::Changed => "changed",
            ScopeKind::Staged => "staged",
            ScopeKind::Branch => "branch",
        };
        row["scope"] = toml_edit::value(kind);
        if let Some(b) = &s.base {
            row["base"] = toml_edit::value(b.as_str());
        }
        set_flag(&mut row, "changed_lines", s.changed_lines);
    }
    for (key, globs) in [("include", &spec.include), ("exclude", &spec.exclude)] {
        if let Some(g) = globs {
            let mut list = toml_edit::Array::new();
            for s in g {
                list.push(s.as_str());
            }
            row[key] = toml_edit::value(list);
        }
    }
    row
}

/// NAME and SPEC as a file of one search (`schema = 1`, then `[[search]]` and its keys).
pub fn print_form(name: &str, spec: &SearchSpec) -> String {
    let mut rows = ArrayOfTables::new();
    rows.push(search_row(name, spec));
    let mut doc = DocumentMut::new();
    doc["schema"] = toml_edit::value(SCHEMA);
    doc["search"] = Item::ArrayOfTables(rows);
    doc.to_string()
}

#[cfg(test)]
mod eld;
#[cfg(test)]
use eld::read_project_eld;
#[cfg(test)]
mod shape_tests;
#[cfg(test)]
mod tests;
