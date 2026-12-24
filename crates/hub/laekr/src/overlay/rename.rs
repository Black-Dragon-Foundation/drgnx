//! `change rename`: one definition and every use of it, as changes of the overlay.

use std::collections::{BTreeMap, BTreeSet};

use hefill::apply::Change;
use hefill::ledger::Sent;
use hrafn::chunk::ParserSet;
use hrafn::resolve::{AmbiguousWhy, DefRef, ResolveView, Site, def_at, uses_of};
use serde_json::Value;

use super::replace::{File, Hit, Lines, Place};

/// The most ambiguous sites that a refusal names.
const LISTED: usize = 30;

/// One rename: the place of the definition, the new name, and what the agent says of the ambiguous uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rename {
    pub def: Place,
    pub to: String,
    /// Ambiguous uses that are uses.
    pub include: Vec<Place>,
    /// Ambiguous uses that are not.
    pub skip: Vec<Place>,
}

/// The definition that the rename is about, and its uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub def: DefRef,
    /// The line and column (from 1) of the name in the definition.
    pub line: u32,
    pub col: u32,
    pub sites: Vec<Site>,
}

/// What a rename did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Renamed {
    pub from: String,
    pub to: String,
    /// The changes of each file.
    pub files: BTreeMap<String, usize>,
}

impl Renamed {
    /// The answer that the agent reads: counts and paths, no text.
    pub fn text(&self) -> String {
        let changes: usize = self.files.values().sum();
        let mut out = format!(
            "renamed `{}` to `{}`: {changes} changes in {} files (in your overlay)\n",
            self.from,
            self.to,
            self.files.len()
        );
        for (path, n) in self.files.iter().take(LISTED) {
            out.push_str(&format!("{path} {n}\n"));
        }
        if self.files.len() > LISTED {
            out.push_str(&format!("and {} more\n", self.files.len() - LISTED));
        }
        out
    }

    /// The files that the rename changes.
    pub fn paths(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }
}

fn bad(why: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(format!("{why}. Nothing is changed"))
}

/// The line of P, a place of one line: a rename is told of lines.
fn line_of(p: &Place) -> villa::Result<u32> {
    match p.lines {
        Lines::Range { start, end, .. } if start == end => Ok(start),
        _ => Err(bad(format!("args: {}: a place of one line", p.path))),
    }
}

/// The rename that ARGS ask for: `def`, `to`, and `include` and `skip`.
pub fn from_args(args: &Value) -> villa::Result<Rename> {
    let Some(obj) = args.as_object() else {
        return Err(bad("args: an object with `def` and `to`"));
    };
    let known = ["def", "to", "include", "skip"];
    if let Some(k) = obj.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(bad(format!("args: unknown key `{k}`")));
    }
    let place = |v: &Value| {
        let place = Place::parse(v.as_str().unwrap_or_default())
            .map_err(|why| bad(format!("args: {why}")))?;
        line_of(&place)?;
        Ok::<_, villa::Error>(place)
    };
    let list = |key: &str| match obj.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a.iter().map(place).collect::<villa::Result<Vec<_>>>(),
        Some(_) => Err(bad(format!("args: `{key}` is a list of places"))),
    };
    let Some(def) = obj.get("def") else {
        return Err(bad(
            "args: `def` is the place of the definition (path:line)",
        ));
    };
    let to = obj.get("to").and_then(Value::as_str).unwrap_or_default();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    if to.is_empty() || !to.chars().all(word) || to.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(bad(format!("args: `to`: {to:?} is not a name")));
    }
    Ok(Rename {
        def: place(def)?,
        to: to.to_owned(),
        include: list("include")?,
        skip: list("skip")?,
    })
}

/// The definition that RENAME names in VIEW, and its uses; SEEN is what the session was sent by its reads.
pub(super) fn find(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    rename: &Rename,
    seen: &[Sent],
) -> villa::Result<Found> {
    let path = &rename.def.path;
    let Some(text) = view.text(path)? else {
        return Err(bad(format!("{path}: no such file")));
    };
    // the place proves itself as a place of `replace` does: its hash, or what the session read
    File::new(path, &text).resolve(&[&rename.def.lines], seen)?;
    let (def, col) = def_at(b, set, path, &text, line_of(&rename.def)?)?;
    if def.name == rename.to {
        return Err(bad("the definition has this name"));
    }
    if def_names(&text).contains(&rename.to) {
        return Err(bad(format!("{path} has a definition of `{}`", rename.to)));
    }
    let sites = uses_of(b, set, view, &def)?;
    Ok(Found {
        line: line_of(&rename.def)?,
        col,
        def,
        sites,
    })
}

/// The names that a line of TEXT declares (`fn a`, `struct A`, …).
fn def_names(text: &str) -> BTreeSet<String> {
    const KEYS: [&str; 7] = ["fn", "struct", "enum", "union", "type", "trait", "const"];
    let mut out = BTreeSet::new();
    for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
        let mut words = line
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty());
        while let Some(w) = words.next() {
            if (KEYS.contains(&w) || w == "static")
                && let Some(name) = words.next()
            {
                out.insert(name.to_owned());
            }
        }
    }
    out
}

fn why_of(why: &AmbiguousWhy) -> &'static str {
    match why {
        AmbiguousWhy::SameNameOtherType => "another type has a method of this name",
        AmbiguousWhy::MacroBody => "in a macro",
        AmbiguousWhy::ReExport => "a re-export",
        AmbiguousWhy::GlobImport => "a glob import may bring it",
        AmbiguousWhy::NoGrammar => "not Rust",
        AmbiguousWhy::Unproven => "not proven",
        AmbiguousWhy::MethodCall => "a method on a value: no types are read",
    }
}

/// The columns (from 1, in bytes) where NAME stands as a word in LINE.
fn words_at(line: &str, name: &str) -> Vec<u32> {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    line.match_indices(name)
        .filter(|(i, _)| {
            !word(line[..*i].chars().next_back()) && !word(line[i + name.len()..].chars().next())
        })
        .map(|(i, _)| i as u32 + 1)
        .collect()
}

/// The columns of NAME in the code spans of a comment LINE: `` `name` ``, `` `name()` `` and `` `…::name` ``.
fn spans_at(line: &str, name: &str) -> Vec<u32> {
    if !line.trim_start().starts_with("//") {
        return Vec::new();
    }
    words_at(line, name)
        .into_iter()
        .filter(|&col| {
            let from = col as usize - 1;
            let before = &line[..from];
            let after = &line[from + name.len()..];
            (before.ends_with('`') || before.ends_with("::"))
                && (after.starts_with('`') || after.starts_with("()`"))
        })
        .collect()
}

/// The changes that make RENAME over TEXTS, the files of the sites of FOUND.
pub(super) fn plan(
    texts: &BTreeMap<String, String>,
    found: &Found,
    rename: &Rename,
) -> villa::Result<(Vec<Change>, Renamed)> {
    let name = found.def.name.as_str();
    // the columns to change on each line of each file
    let mut at: BTreeMap<&str, BTreeMap<u32, BTreeSet<u32>>> = BTreeMap::new();
    at.entry(&rename.def.path)
        .or_default()
        .entry(found.line)
        .or_default()
        .insert(found.col);
    let mut ambiguous: BTreeMap<(&str, u32), &AmbiguousWhy> = BTreeMap::new();
    for site in &found.sites {
        match site {
            Site::Proven { path, line, col } => {
                at.entry(path)
                    .or_default()
                    .entry(*line)
                    .or_default()
                    .insert(*col);
            }
            Site::Ambiguous {
                path, line, why, ..
            } => {
                ambiguous.insert((path, *line), why);
            }
        }
    }
    // what the agent says of the ambiguous ones
    let mut included = Vec::new();
    for (key, list) in [("include", &rename.include), ("skip", &rename.skip)] {
        for place in list {
            let line = line_of(place)?;
            let Some(((path, _), _)) = ambiguous.remove_entry(&(place.path.as_str(), line)) else {
                return Err(bad(format!(
                    "args: `{key}`: {}:{line}: no ambiguous use of `{name}` there",
                    place.path
                )));
            };
            if key == "include" {
                included.push((path, line));
            }
        }
    }
    if !ambiguous.is_empty() {
        let mut list: Vec<String> = ambiguous
            .iter()
            .take(LISTED)
            .map(|((path, line), why)| format!("{path}:{line} ({})", why_of(why)))
            .collect();
        if ambiguous.len() > LISTED {
            list.push(format!("and {} more", ambiguous.len() - LISTED));
        }
        return Err(bad(format!(
            "{} uses of `{name}` are not proven: {}. Call again with each in `include` (it is a use) or `skip` (it is not)",
            ambiguous.len(),
            list.join(", ")
        )));
    }
    for (path, line) in included {
        let text = texts.get(path).map(String::as_str).unwrap_or_default();
        let held = text.lines().nth(line as usize - 1).unwrap_or_default();
        at.entry(path)
            .or_default()
            .entry(line)
            .or_default()
            .extend(words_at(held, name));
    }
    let mut changes = Vec::new();
    let mut done = Renamed {
        from: name.to_owned(),
        to: rename.to.clone(),
        files: BTreeMap::new(),
    };
    for (path, lines) in &mut at {
        let Some(text) = texts.get(*path) else {
            return Err(bad(format!("{path}: no such file")));
        };
        for (i, line) in text.lines().enumerate() {
            let cols = spans_at(line, name);
            if !cols.is_empty() {
                lines.entry(i as u32 + 1).or_default().extend(cols);
            }
        }
        let file = File::new(path, text);
        let mut hits = Vec::new();
        for (&line, cols) in lines.iter() {
            for &col in cols {
                let from = file.start_of(line as usize) + col as usize - 1;
                let to = from + name.len();
                if text.get(from..to) != Some(name) {
                    return Err(bad(format!(
                        "{path}:{line}: `{name}` is not where the resolver saw it"
                    )));
                }
                hits.push(Hit {
                    from,
                    to,
                    new: rename.to.clone(),
                });
            }
        }
        done.files.insert((*path).to_owned(), hits.len());
        file.blocks(&hits, &mut changes, &mut Vec::new());
    }
    Ok((changes, done))
}

#[cfg(test)]
mod tests;
