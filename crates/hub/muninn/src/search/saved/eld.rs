//! The old reader of the Lisp file `.drgnx/searches.eld`, kept for the golden test until the switch.

use huginn::read::{Limits, read_all};
use huginn::value::{Datum, Node};
use runstav::methods::search::{FindQuery, ScopeKind, SearchScope, SearchSpec};

use super::PROJECT_FILE;

/// The searches a Lisp file holds, and a message for each form refused.
pub(super) fn read_project_eld(text: &[u8]) -> (Vec<(String, SearchSpec)>, Vec<String>) {
    let nodes = match read_all(text, Limits::default()) {
        Ok(n) => n,
        Err(r) => return (Vec::new(), vec![format!("{PROJECT_FILE}: {r}")]),
    };
    let mut got = Vec::new();
    let mut problems = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        match parse_form(n) {
            Ok(s) => got.push(s),
            Err(why) => problems.push(format!("{PROJECT_FILE}, form {}: {why}", i + 1)),
        }
    }
    (got, problems)
}

/// A boolean: `t` or `nil`.
fn flag(key: &str, v: &Node) -> Result<bool, String> {
    match &v.datum {
        Datum::Sym(s) if s == "t" => Ok(true),
        Datum::Sym(s) if s == "nil" => Ok(false),
        _ => Err(format!("{key} takes t or nil")),
    }
}

fn string(key: &str, v: &Node) -> Result<String, String> {
    match &v.datum {
        Datum::Str(s) => Ok(s.clone()),
        _ => Err(format!("{key} takes a string")),
    }
}

/// Globs: a string or a list of strings.
fn strings(key: &str, v: &Node) -> Result<Vec<String>, String> {
    match &v.datum {
        Datum::Str(s) => Ok(vec![s.clone()]),
        Datum::List(items) => items.iter().map(|i| string(key, i)).collect(),
        _ => Err(format!("{key} takes a string or a list of strings")),
    }
}

fn symbol<'a>(key: &str, v: &'a Node) -> Result<&'a str, String> {
    match &v.datum {
        Datum::Sym(s) => Ok(s),
        _ => Err(format!("{key} takes a symbol")),
    }
}

/// One form: a plist of the keys below, as data.
fn parse_form(n: &Node) -> Result<(String, SearchSpec), String> {
    let Datum::List(items) = &n.datum else {
        return Err("not a list of keys and values".into());
    };
    if items.len() % 2 != 0 {
        return Err("a key without a value".into());
    }
    let mut seen: Vec<&str> = Vec::new();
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
    for kv in items.chunks(2) {
        let key = match &kv[0].datum {
            Datum::Sym(s) if s.starts_with(':') => s.as_str(),
            _ => return Err("a key is a keyword (:name, :query, …)".into()),
        };
        if seen.contains(&key) {
            return Err(format!("{key} twice"));
        }
        seen.push(key);
        let v = &kv[1];
        match key {
            ":name" => name = Some(string(key, v)?),
            ":mode" => mode = symbol(key, v)?.to_owned(),
            ":query" => query = Some(string(key, v)?),
            ":case" => case = Some(flag(key, v)?),
            ":word" => word = Some(flag(key, v)?),
            ":regexp" => regexp = Some(flag(key, v)?),
            ":lang" => lang = Some(symbol(key, v)?.to_owned()),
            ":replace" => spec.replace = Some(string(key, v)?),
            ":scope" => {
                kind = Some(match symbol(key, v)? {
                    "project" => ScopeKind::Project,
                    "file" => ScopeKind::File,
                    "open" => ScopeKind::Open,
                    "changed" => ScopeKind::Changed,
                    "staged" => ScopeKind::Staged,
                    "branch" => ScopeKind::Branch,
                    other => return Err(format!("no scope {other}")),
                })
            }
            ":base" => base = Some(string(key, v)?),
            ":changed-lines" => changed_lines = Some(flag(key, v)?),
            ":include" => spec.include = Some(strings(key, v)?),
            ":exclude" => spec.exclude = Some(strings(key, v)?),
            other => return Err(format!("unknown key {other}")),
        }
    }
    let name = name.ok_or("no :name")?;
    if lang.is_some() && mode != "pattern" {
        return Err(":lang is a pattern search's".into());
    }
    let query = query.ok_or("no :query")?;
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
            kind: kind.ok_or(":base and :changed-lines need a :scope")?,
            base,
            changed_lines,
            files: None,
        });
    }
    Ok((name, spec))
}
