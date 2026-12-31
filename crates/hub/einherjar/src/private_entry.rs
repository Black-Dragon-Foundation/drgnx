//! What of a session's entry is written to the disk, or told to a manager agent (docs/develop/hub.md, "Private files").
//! One function decides for a tool step and an answered question: each path that the entry names, in its places, its
//! comparison, its input, the words of its command and the names that its output says, is asked about as
//! `files/private` asks. Only [`Privacy::Normal`] lets the text of the entry through; a name that no folder can judge is
//! private. A search keeps its words and the number of its hits, never its output.
//!
//! test-pattern: table (what an entry names, on a temporary folder; the word about each path given by the test)

use crate::host::Host;
use hattr::host::Boxed;
use runstav::methods::agents::{Entry, EntryType, Slice};
use runstav::methods::files::Privacy;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

/// Who says what each path is: the hub, and in a test its table.
pub(crate) trait Judge: Sync {
    fn words_of(&self, paths: Vec<PathBuf>) -> Boxed<'_, villa::Result<Vec<Privacy>>>;
}

impl Judge for dyn Host {
    fn words_of(&self, paths: Vec<PathBuf>) -> Boxed<'_, villa::Result<Vec<Privacy>>> {
        self.private(paths)
    }
}

/// The most different words of one entry that are looked at; an entry with more is private.
const MOST_WORDS: usize = 50_000;

/// What a private entry keeps: its kind of work, its state and its times, never its text.
const KEPT: [&str; 8] = [
    "id",
    "kind",
    "status",
    "step",
    "secs",
    "orphaned",
    "messageId",
    "at",
];

/// The keys of a tool's input that name a file.
const PATH_KEYS: [&str; 6] = [
    "file_path",
    "path",
    "filePath",
    "notebook_path",
    "file",
    "paths",
];

/// The files that one entry names.
#[derive(Default)]
struct Named {
    paths: BTreeSet<PathBuf>,
    /// The name of a file that nothing can judge (a relative one with no folder), or of the entry itself when it holds
    /// more words than are looked at.
    unknown: Option<String>,
}

impl Named {
    fn lose(&mut self, name: &str) {
        if self.unknown.is_none() {
            self.unknown = Some(file_name(Path::new(name)));
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "a file".to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Where relative names of one session lie.
struct Folders {
    cwd: Option<PathBuf>,
    home: Option<PathBuf>,
}

impl Folders {
    /// NAME as a path under BASE; none when nothing says where it lies.
    fn resolve(&self, base: Option<&Path>, name: &str) -> Option<PathBuf> {
        if name == "~" {
            return self.home.clone();
        }
        if let Some(rest) = name.strip_prefix("~/") {
            return self.home.as_ref().map(|h| h.join(rest));
        }
        if name.starts_with('/') {
            return Some(PathBuf::from(name));
        }
        base.map(|b| b.join(name.strip_prefix("./").unwrap_or(name)))
    }
}

/// The words of TEXT that can name a file; an output also splits at `:` (`path:line:text`).
fn words(text: &str, output: bool) -> impl Iterator<Item = &str> {
    text.split(move |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '`'
                    | '('
                    | ')'
                    | '<'
                    | '>'
                    | '|'
                    | '&'
                    | ';'
                    | ','
                    | '='
                    | '['
                    | ']'
                    | '{'
                    | '}'
            )
            || (output && c == ':')
    })
    .map(|w| w.trim_end_matches(['.', ':']))
    .filter(|w| !w.is_empty() && !w.contains("://") && *w != "-")
}

/// Every string under V, without the `type` words that only say which kind of block it is.
fn strings<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
        Value::Object(o) => o
            .iter()
            .filter(|(k, _)| *k != "type")
            .for_each(|(_, v)| strings(v, out)),
        _ => {}
    }
}

/// The paths that the entry says are its own: its places, its comparisons and the paths of its input.
fn places(rest: &Map<String, Value>) -> Vec<&str> {
    let mut out = Vec::new();
    for key in ["locations", "content"] {
        for item in rest
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            out.extend(item.get("path").and_then(Value::as_str));
        }
    }
    if let Some(input) = rest.get("rawInput") {
        for key in PATH_KEYS {
            if let Some(v) = input.get(key) {
                strings(v, &mut out);
            }
        }
    }
    out.retain(|p| !p.is_empty());
    out
}

/// The words that the agent asked for: a command and the title.
fn command_texts(rest: &Map<String, Value>) -> Vec<&str> {
    let mut out = Vec::new();
    if let Some(input) = rest.get("rawInput") {
        for key in ["command", "cmd"] {
            if let Some(v) = input.get(key) {
                strings(v, &mut out);
            }
        }
    }
    out.extend(rest.get("title").and_then(Value::as_str));
    out
}

/// The texts that the tool answered: what `content` shows, the raw output and the agent's own data.
fn output_texts(rest: &Map<String, Value>) -> Vec<&str> {
    let mut out = Vec::new();
    for item in rest
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        // a comparison holds the file's text, not names that the output says
        if item.get("type").and_then(Value::as_str) != Some("diff") {
            strings(item.get("content").unwrap_or(item), &mut out);
        }
    }
    for key in ["rawOutput", "meta"] {
        if let Some(v) = rest.get(key) {
            strings(v, &mut out);
        }
    }
    out
}

fn is_search(rest: &Map<String, Value>) -> bool {
    rest.get("kind").and_then(Value::as_str) == Some("search")
}

/// What the entry names.
fn named(b: &saman::Blocking, folders: &Folders, rest: &Map<String, Value>) -> Named {
    let mut named = Named::default();
    let cwd = folders.cwd.as_deref();
    for place in places(rest) {
        match folders.resolve(cwd, place) {
            Some(path) => {
                named.paths.insert(path);
            }
            None => named.lose(place),
        }
    }

    let asked: Vec<&str> = command_texts(rest)
        .into_iter()
        .flat_map(|t| words(t, false))
        .collect();
    // a command moves between folders: each folder that it names is a base of its other words
    let mut bases: Vec<PathBuf> = cwd.map(Path::to_path_buf).into_iter().collect();
    for word in &asked {
        if bases.len() < 16
            && let Some(dir) = folders.resolve(cwd, word)
            && !bases.contains(&dir)
            && eitri::fs::metadata(b, &dir).is_ok_and(|m| m.is_dir())
        {
            bases.push(dir);
        }
    }

    // a search says nothing on the disk of what it found, so only what was asked counts
    let said: Vec<&str> = if is_search(rest) {
        Vec::new()
    } else {
        output_texts(rest)
            .into_iter()
            .flat_map(|t| words(t, true))
            .collect()
    };

    let mut seen = HashSet::new();
    for (word, output) in asked
        .into_iter()
        .map(|w| (w, false))
        .chain(said.into_iter().map(|w| (w, true)))
    {
        if !seen.insert((word, output)) {
            continue;
        }
        if seen.len() > MOST_WORDS {
            named.lose("this step");
            break;
        }
        let secret = stig::secret::named(word);
        let slash = word.contains('/');
        let folders_of: Vec<Option<&Path>> = if bases.is_empty() {
            vec![None]
        } else {
            bases.iter().map(|b| Some(b.as_path())).collect()
        };
        for base in folders_of {
            let Some(path) = folders.resolve(base, word) else {
                if secret || slash {
                    named.lose(word);
                }
                continue;
            };
            let there = eitri::fs::metadata(b, &path);
            // the output names folders that it only lists; a word of a command names what it works on
            if output && !secret && there.as_ref().is_ok_and(|m| m.is_dir()) {
                continue;
            }
            let gone_file = slash
                && (path.extension().is_some()
                    || path.parent().is_some_and(|p| eitri::fs::present(b, p)));
            if secret || there.is_ok() || gone_file {
                named.paths.insert(path);
            }
        }
    }
    named
}

/// REST without its text, with the name of the private file.
fn hidden(rest: &mut Map<String, Value>, name: &str) {
    rest.retain(|k, _| KEPT.contains(&k.as_str()));
    rest.insert("private".into(), json!(true));
    rest.insert("title".into(), json!(name));
    rest.insert("locations".into(), json!([{ "path": name }]));
}

/// REST of a search without what it found: its words stay, with the number of its hits.
fn hits_only(rest: &mut Map<String, Value>) {
    let hits = output_texts(rest)
        .iter()
        .flat_map(|t| t.lines())
        .filter(|l| !l.trim().is_empty())
        .count();
    let had = ["content", "rawOutput", "meta", "locations", "outputBytes"]
        .into_iter()
        .filter(|k| rest.remove(*k).is_some())
        .count();
    if had > 0 {
        rest.insert("hits".into(), json!(hits));
    }
}

fn judged_kind(kind: EntryType) -> bool {
    matches!(kind, EntryType::Tool | EntryType::Answered)
}

/// ENTRIES of the session that works in CWD, each private one without its text. HOST says what each path is; with none,
/// or with no answer from it, every named path counts as private.
pub(crate) async fn judged<J: Judge + ?Sized>(
    host: Option<&J>,
    cwd: Option<PathBuf>,
    mut entries: Vec<(u64, Entry)>,
) -> Vec<(u64, Entry)> {
    if !entries.iter().any(|(_, e)| judged_kind(e.kind)) {
        return entries;
    }
    let folders = Folders {
        cwd,
        home: stig::var_os(stig::HOME_VAR).map(PathBuf::from),
    };
    let looked = crate::clock::blocking(move |b| {
        let named: Vec<Option<Named>> = entries
            .iter()
            .map(|(_, e)| judged_kind(e.kind).then(|| named(b, &folders, &e.rest)))
            .collect();
        (entries, named)
    })
    .await;
    let (entries_back, named) = match looked {
        Ok(looked) => looked,
        Err(e) => {
            // the entries went with the look; nothing of them is written
            tracing::error!("the files of a session's steps cannot be looked at: {e}");
            return Vec::new();
        }
    };
    entries = entries_back;
    let all: Vec<PathBuf> = named
        .iter()
        .flatten()
        .flat_map(|n| n.paths.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let answer = match host {
        Some(host) if !all.is_empty() => host.words_of(all.clone()).await.ok(),
        _ => None,
    };
    let word: BTreeMap<&Path, Privacy> = match &answer {
        Some(answer) => all
            .iter()
            .map(PathBuf::as_path)
            .zip(answer.iter().copied())
            .collect(),
        None => BTreeMap::new(),
    };
    for ((_, entry), named) in entries.iter_mut().zip(named) {
        let Some(named) = named else {
            continue;
        };
        let private = named.unknown.or_else(|| {
            named
                .paths
                .iter()
                .find(|p| word.get(p.as_path()) != Some(&Privacy::Normal))
                .map(|p| file_name(p))
        });
        match private {
            Some(name) => hidden(&mut entry.rest, &name),
            None if is_search(&entry.rest) => hits_only(&mut entry.rest),
            None => {}
        }
    }
    entries
}

/// What a manager agent reads in place of the name of a private file, and of a text about it.
const A_PRIVATE_FILE: &str = "a private file";

/// Every string of V, to be changed in place.
fn strings_mut<'a>(v: &'a mut Value, out: &mut Vec<&'a mut String>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter_mut().for_each(|v| strings_mut(v, out)),
        Value::Object(o) => o.values_mut().for_each(|v| strings_mut(v, out)),
        _ => {}
    }
}

/// The words of TEXTS that name a private file under CWD, longest first; none when the files cannot be looked at.
async fn private_words<J: Judge + ?Sized>(
    host: Option<&J>,
    cwd: PathBuf,
    texts: Vec<String>,
) -> Option<Vec<String>> {
    let folders = Folders {
        cwd: Some(cwd),
        home: stig::var_os(stig::HOME_VAR).map(PathBuf::from),
    };
    let looked = crate::clock::blocking(move |b| {
        let mut lost: BTreeSet<String> = BTreeSet::new();
        let mut named: Vec<(String, PathBuf)> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let cwd = folders.cwd.as_deref();
        for word in texts.iter().flat_map(|t| words(t, true)) {
            if !seen.insert(word) {
                continue;
            }
            let secret = stig::secret::named(word);
            let slash = word.contains('/');
            if seen.len() > MOST_WORDS {
                // too many to look at: what looks like a name is not told
                if secret || slash {
                    lost.insert(word.to_owned());
                }
                continue;
            }
            match folders.resolve(cwd, word) {
                Some(path) => {
                    let there = eitri::fs::metadata(b, &path);
                    let gone_file = slash
                        && (path.extension().is_some()
                            || path.parent().is_some_and(|p| eitri::fs::present(b, p)));
                    if secret || there.as_ref().is_ok_and(|m| !m.is_dir()) || gone_file {
                        named.push((word.to_owned(), path));
                    }
                }
                None if secret || slash => {
                    lost.insert(word.to_owned());
                }
                None => {}
            }
        }
        (lost, named)
    })
    .await;
    let (mut private, named) = match looked {
        Ok(looked) => looked,
        Err(e) => {
            tracing::error!("the files of a text cannot be looked at: {e}");
            return None;
        }
    };
    let paths: Vec<PathBuf> = named.iter().map(|(_, p)| p.clone()).collect();
    let answer = match host {
        Some(host) if !paths.is_empty() => host.words_of(paths).await.ok(),
        _ => None,
    };
    for (i, (word, _)) in named.into_iter().enumerate() {
        if answer.as_ref().and_then(|a| a.get(i)) != Some(&Privacy::Normal) {
            private.insert(word);
        }
    }
    let mut private: Vec<String> = private.into_iter().collect();
    private.sort_by_key(|w| std::cmp::Reverse(w.len()));
    Some(private)
}

/// Whether TEXTS, written in CWD, name a private file. True also when the files cannot be looked at or judged: a
/// caller that may not store private text stores nothing then.
pub(crate) async fn names_private<J: Judge + ?Sized>(
    host: Option<&J>,
    cwd: PathBuf,
    texts: Vec<String>,
) -> bool {
    private_words(host, cwd, texts)
        .await
        .is_none_or(|private| !private.is_empty())
}

/// [`names_private`] of a job of the runners, whose folder is ROOT: what its card may keep.
pub async fn names_private_file(host: &dyn Host, root: PathBuf, texts: Vec<String>) -> bool {
    names_private(Some(host), root, texts).await
}

/// TEXT for another agent: without the secrets that it holds, and with no name of a private file.
fn told_string(text: &str, private: &[String]) -> String {
    let mut out = fylgja::transcript::redact(text);
    for word in private {
        if out.contains(word.as_str()) {
            out = out.replace(word.as_str(), A_PRIVATE_FILE);
        }
    }
    out
}

/// TEXT that another agent is given (a hand-over), written in CWD: redacted, with [`A_PRIVATE_FILE`] in the place of
/// each private path. When the files cannot be looked at, none of it is given.
pub(crate) async fn told_text<J: Judge + ?Sized>(
    host: Option<&J>,
    cwd: PathBuf,
    text: String,
) -> String {
    match private_words(host, cwd, vec![text.clone()]).await {
        Some(private) => told_string(&text, &private),
        None => String::new(),
    }
}

/// SLICE as a manager agent is told it: each step on a private file without its text, and in every string no secret and
/// no private path.
pub(crate) async fn told<J: Judge + ?Sized>(
    host: Option<&J>,
    cwd: PathBuf,
    mut slice: Slice,
) -> Slice {
    slice.entries = judged(host, Some(cwd.clone()), std::mem::take(&mut slice.entries)).await;
    let mut texts: Vec<&mut String> = Vec::new();
    let mut values: Vec<Value> = slice
        .entries
        .iter_mut()
        .map(|(_, e)| Value::Object(std::mem::take(&mut e.rest)))
        .collect();
    for v in &mut values {
        strings_mut(v, &mut texts);
    }
    for step in &mut slice.steps {
        if let Some(d) = step.detail.as_mut() {
            texts.extend(
                [&mut d.path, &mut d.query, &mut d.title, &mut d.url]
                    .into_iter()
                    .flatten(),
            );
        }
    }
    let all: Vec<String> = texts.iter().map(|t| (**t).clone()).collect();
    match private_words(host, cwd, all).await {
        Some(private) => {
            for t in texts {
                *t = told_string(t, &private);
            }
        }
        None => texts.into_iter().for_each(String::clear),
    }
    for ((_, e), v) in slice.entries.iter_mut().zip(values) {
        if let Value::Object(rest) = v {
            e.rest = rest;
        }
    }
    slice
}

#[cfg(test)]
mod tests;
