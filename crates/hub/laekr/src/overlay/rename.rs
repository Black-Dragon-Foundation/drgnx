//! `change rename`: one definition and every use of it, as changes of the overlay.

use hefill::handle::{Checkout, Handle, Index, line_hash};
use std::collections::{BTreeMap, BTreeSet};

use hefill::apply::Change;
use hefill::ledger::Sent;
use hrafn::chunk::ParserSet;
use hrafn::resolve::{
    AmbiguousWhy, DefRef, Defined, ResolveView, Site, binds, def_at, defs_in, is_block, uses_of,
};
use serde_json::Value;

use super::replace::{File, Hit, Lines, Place, Proof, Shown, changed_lines, short};

/// One rename: the place of the definition, the new name, and what the agent says of the ambiguous uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rename {
    pub def: Place,
    /// The name of the definition that the handle of `def` holds.
    pub name: Option<String>,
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
    /// The changed blocks, in file order.
    pub shown: Vec<Shown>,
    /// What the answer says of the files that are not Rust and hold the old name; empty when none does.
    pub others: String,
    /// The language server that proved the places; none: the built rules.
    pub by: Option<String>,
}

impl Renamed {
    /// The answer that the agent reads: the counts, the changed lines before and after, and what proves them.
    pub fn text(&self) -> String {
        let changes: usize = self.files.values().sum();
        let mut out = format!(
            "renamed `{}` to `{}`: {changes} changes in {} files (in your overlay)\n",
            self.from,
            self.to,
            self.files.len()
        );
        changed_lines(&self.shown, &mut out);
        out.push_str(&self.others);
        match &self.by {
            Some(server) => out.push_str(&format!(
                "Proven by the language server {server}: `tx check` with `paths` shows its problems.\n"
            )),
            None => out.push_str(
                "The resolver reads no types: `tx check` with `paths`, then your type check, is the proof.\n",
            ),
        }
        out
    }

    /// The files that the rename changes.
    pub fn paths(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }
}

pub(super) fn bad(why: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(format!("{why}. Nothing is changed"))
}

/// The line of P, a place of one line: a rename is told of lines.
pub(super) fn line_of(p: &Place) -> villa::Result<u32> {
    match p.lines {
        Lines::Range { start, end, .. } if start == end => Ok(start),
        _ => Err(bad(format!("args: {}: a place of one line", p.path))),
    }
}

/// The `def` of a change op: its place, and the name that its handle holds. A handle can be more than one line;
/// [`def_line`] finds the definition.
pub(super) fn def_arg(v: &Value) -> villa::Result<(Place, Option<String>)> {
    const PASS: &str = "pass the handle that code op=symbols gives for the definition, or path:line@hash of the line with \
                        its name";
    let s = v.as_str().unwrap_or_default();
    let place = Place::parse(s).map_err(|why| bad(format!("args: `def`: {why}; {PASS}")))?;
    if matches!(place.lines, Lines::All) {
        return Err(bad(format!(
            "args: `def`: {}:all names no one definition; {PASS}",
            place.path
        )));
    }
    Ok((place, Handle::parse(s).and_then(|h| h.symbol)))
}

/// The line of the name of the definition that DEF names in TEXT, and its name and last line where they are known. A
/// place whose lines are a definition's own (the handle of `symbols` or `outline`) names that one, of the name NAME when
/// the handle holds one. Any other place names the only definition whose name is in its lines: the `#name` of a `search`
/// hit is the first symbol of its chunk alone, so it chooses none of several. The lines of an `impl` block, with no
/// name, name nothing in it.
pub(super) fn def_line(
    b: &saman::Blocking,
    set: &ParserSet,
    text: &str,
    def: &Place,
    name: Option<&str>,
    checkout: &Checkout,
) -> villa::Result<(u32, Option<String>, Option<u32>)> {
    let path = &def.path;
    let Lines::Range { start, end, .. } = def.lines else {
        return Ok((line_of(def)?, None, None));
    };
    // `Type::method` and `Type.method` name the method
    let name = name.map(|n| n.rsplit([':', '.']).next().unwrap_or(n));
    let named = |d: &Defined| name.is_none_or(|name| name == d.name);
    let found = defs_in(b, set, path, text, start, end)?;
    let chosen = |d: &Defined| -> villa::Result<(u32, Option<String>, Option<u32>)> {
        Ok((d.line, Some(d.name.clone()), Some(d.end)))
    };
    // one line with no name is a line, not a definition's own lines
    let handle = name.is_some() || start != end;
    let mut own = found
        .iter()
        .filter(|d| handle && (d.start, d.end) == (start, end) && named(d));
    if let (Some(d), None) = (own.next(), own.next()) {
        return chosen(d);
    }
    let block = name.is_none() && start != end && is_block(b, set, path, text, start, end)?;
    match found.as_slice() {
        [d] if named(d) && !block => chosen(d),
        // one line with no definition that is taken: `def_at` says why
        [] if start == end => Ok((start, name.map(str::to_owned), None)),
        [] => Err(bad(format!(
            "args: `def`: {path}:{start}-{end}: no definition that this op takes has its name in these lines. Pass the \
             handle that code op=symbols gives for the definition, or path:line@hash of the line with its name"
        ))),
        several => Err(bad(format!(
            "args: `def`: {path}:{start}-{end} does not name one definition. Pass one of these as `def`: {}",
            passable(path, text, several, checkout).join(", ")
        ))),
    }
}

/// Each of DEFS as a `def` that a change op takes: the place of its line with the proof of that line, or its handle
/// where another definition has its name on the same line.
fn passable(path: &str, text: &str, defs: &[Defined], checkout: &Checkout) -> Vec<String> {
    let file = Index::new(text);
    defs.iter()
        .map(|d| {
            let shares = defs.iter().filter(|o| o.line == d.line).count() > 1;
            let place = if shares {
                file.handle(path, Some(&d.name), d.start, d.end)
                    .text(checkout)
            } else {
                let held = file.text(d.line, d.line);
                let proof = file.proof(d.line, d.line, line_hash(&held));
                checkout.place(path, d.line, &proof)
            };
            format!("{place} ({})", d.name)
        })
        .collect()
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
            "args: `def` is the place of the definition (path:line@hash or its handle)",
        ));
    };
    let to = obj.get("to").and_then(Value::as_str).unwrap_or_default();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    if to.is_empty() || !to.chars().all(word) || to.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(bad(format!("args: `to`: {to:?} is not a name")));
    }
    let (def, name) = def_arg(def)?;
    Ok(Rename {
        def,
        name,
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
    checkout: &Checkout,
) -> villa::Result<Found> {
    let path = &rename.def.path;
    let Some(text) = view.text(path)? else {
        return Err(bad(format!("{path}: no such file")));
    };
    // the place proves itself as a place of `replace` does: its hash, or what the session read
    File::new(path, &text, checkout).definition(&rename.def.lines, seen)?;
    let (line, name, end) = def_line(b, set, &text, &rename.def, rename.name.as_deref(), checkout)?;
    let (def, col) = def_at(b, set, path, &text, line, name.as_deref(), end)?;
    if def.name == rename.to {
        return Err(bad("the definition has this name"));
    }
    if def_names(&text).contains(&rename.to) {
        return Err(bad(format!("{path} has a definition of `{}`", rename.to)));
    }
    let sites = uses_of(b, set, view, &def)?;
    // a file that uses the definition must not have the new name for something else
    let users: BTreeSet<&str> = sites
        .iter()
        .filter_map(|site| match site {
            Site::Proven { path: at, .. } if at != path => Some(at.as_str()),
            _ => None,
        })
        .collect();
    for user in users {
        if let Some(t) = view.text(user)?
            && binds(b, set, user, &t, &rename.to)?
        {
            return Err(bad(format!("{user} has a `{}`", rename.to)));
        }
    }
    Ok(Found {
        line,
        col,
        def,
        sites,
    })
}

/// The names that a line of TEXT declares (`fn a`, `struct A`, …).
pub(super) fn def_names(text: &str) -> BTreeSet<String> {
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
        AmbiguousWhy::AsValue => "used as a function value: change it by hand and put it in `skip`",
        AmbiguousWhy::ServerSilent => "the language server says nothing about it",
        AmbiguousWhy::NotRenamed => {
            "the language server names this definition and did not rename it"
        }
        AmbiguousWhy::ServerLimit => "not asked: too many places",
        AmbiguousWhy::NoServer => "no language server runs here",
        AmbiguousWhy::Named => "names the old module: `include` rewrites it, `skip` leaves it",
    }
}

/// The columns (from 1, in bytes) where NAME stands as a word in LINE.
pub fn words_at(line: &str, name: &str) -> Vec<u32> {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    line.match_indices(name)
        .filter(|(i, _)| {
            !word(line[..*i].chars().next_back()) && !word(line[i + name.len()..].chars().next())
        })
        .map(|(i, _)| i as u32 + 1)
        .collect()
}

/// The columns of the name in the code spans of a comment LINE that name the definition: `` `name` `` and `` `name()` ``,
/// and for a method only `` `Type::name` ``, because a bare method name can be another type's.
fn spans_at(line: &str, def: &DefRef) -> Vec<u32> {
    if !line.trim_start().starts_with("//") {
        return Vec::new();
    }
    let opening = match &def.definer {
        Some(definer) => format!("`{definer}::"),
        None => "`".to_owned(),
    };
    words_at(line, &def.name)
        .into_iter()
        .filter(|&col| {
            let from = col as usize - 1;
            let after = &line[from + def.name.len()..];
            line[..from].ends_with(&opening) && (after.starts_with('`') || after.starts_with("()`"))
        })
        .collect()
}

/// The most places that a refusal lists.
const LISTED: usize = 40;

/// The most files that are not Rust that an answer names.
const NAMED: usize = 5;

/// What an answer says of FILES, the files that are not Rust and hold NAME: how many, and the first names. No use in
/// them is proven or asked for, but one in a document or a test case can need a change by hand.
fn other_files(name: &str, files: &BTreeSet<&str>) -> String {
    if files.is_empty() {
        return String::new();
    }
    let n = files.len();
    let are = if n == 1 {
        "file that is"
    } else {
        "files that are"
    };
    let names: Vec<&str> = files.iter().take(NAMED).copied().collect();
    let more = match n - names.len() {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!(
        "`{name}` is also in {n} {are} not Rust (not changed): {}{more}\n",
        names.join(", ")
    )
}

/// The refusal of a rename that has unproven uses that the agent did not answer: each as the place that `include` and
/// `skip` take, with its line and why; at most [`LISTED`] of them, with the count of each reason when there are more.
fn unanswered(
    name: &str,
    proven: usize,
    left: &BTreeMap<(&str, u32), (BTreeSet<u32>, &AmbiguousWhy)>,
    texts: &BTreeMap<String, String>,
    others: &str,
    checkout: &Checkout,
) -> villa::Error {
    let mut out = format!(
        "Nothing is changed: {} uses of `{name}` are not proven ({proven} are). Copy each place below into `include` (it \
         is a use) or `skip` (it is not) and call again:",
        left.len()
    );
    let more = left.len().saturating_sub(LISTED);
    if more > 0 {
        let mut reasons: BTreeMap<&AmbiguousWhy, usize> = BTreeMap::new();
        for (_, why) in left.values() {
            *reasons.entry(why).or_default() += 1;
        }
        let reasons: Vec<String> = reasons
            .iter()
            .map(|(why, n)| format!("{n} {}", why_of(why)))
            .collect();
        out.push_str(&format!(
            "\nBy reason: {}. The first {LISTED}:",
            reasons.join("; ")
        ));
    }
    let mut indexes: BTreeMap<&str, hefill::handle::Index> = BTreeMap::new();
    for ((path, line), (_, why)) in left.iter().take(LISTED) {
        let text = texts.get(*path).map(String::as_str).unwrap_or_default();
        let held = text.lines().nth(*line as usize - 1).unwrap_or_default();
        let index = indexes
            .entry(*path)
            .or_insert_with(|| hefill::handle::Index::new(text));
        let proof = index.proof(*line, *line, hefill::handle::line_hash(held));
        out.push_str(&format!(
            "\n{}: {}  [{}]",
            checkout.place(path, *line, &proof),
            short(held),
            why_of(why)
        ));
    }
    if more > 0 {
        out.push_str(&format!(
            "\n{more} more. Call again with these in `include` or `skip`: the answer lists the next ones. For a name \
             that many types have, `search` and `replace` are the shorter way."
        ));
    }
    if !others.is_empty() {
        out.push('\n');
        out.push_str(others.trim_end());
    }
    villa::Error::invalid(out)
}

/// The uses that a change applies to: the proven ones and those that the agent put in `include`.
pub(super) struct Answered {
    /// The columns of the name on each line of each file.
    pub at: BTreeMap<String, BTreeMap<u32, BTreeSet<u32>>>,
    /// What the answer says of the files that are not Rust and hold the name.
    pub others: String,
}

/// SITES of the name NAME in TEXTS with what INCLUDE and SKIP say of the unproven ones; a refusal that lists those that
/// neither answers.
pub(super) fn answered(
    texts: &BTreeMap<String, String>,
    sites: &[Site],
    name: &str,
    include: &[Place],
    skip: &[Place],
    checkout: &Checkout,
) -> villa::Result<Answered> {
    let mut at: BTreeMap<String, BTreeMap<u32, BTreeSet<u32>>> = BTreeMap::new();
    // the unproven lines, with the columns where the resolver saw the name
    let mut ambiguous: BTreeMap<(&str, u32), (BTreeSet<u32>, &AmbiguousWhy)> = BTreeMap::new();
    let mut proven = 0;
    let mut foreign: BTreeSet<&str> = BTreeSet::new();
    for site in sites {
        match site {
            Site::Ambiguous {
                path,
                why: AmbiguousWhy::NoGrammar,
                ..
            } => {
                foreign.insert(path);
            }
            Site::Proven { path, line, col } => {
                proven += 1;
                at.entry(path.clone())
                    .or_default()
                    .entry(*line)
                    .or_default()
                    .insert(*col);
            }
            Site::Ambiguous {
                path,
                line,
                col,
                why,
            } => {
                ambiguous
                    .entry((path, *line))
                    .or_insert_with(|| (BTreeSet::new(), why))
                    .0
                    .insert(*col);
            }
        }
    }
    // what the agent says of the unproven ones
    for (key, list) in [("include", include), ("skip", skip)] {
        for place in list {
            let line = line_of(place)?;
            let label = format!("{}:{line}", place.path);
            if !matches!(
                place.lines,
                Lines::Range {
                    proof: Proof::Shown(_),
                    ..
                }
            ) {
                return Err(bad(format!(
                    "args: `{key}`: {label}: copy the place as the answer gives it, path:line@hash"
                )));
            }
            let Some(((path, _), (cols, _))) = ambiguous.remove_entry(&(place.path.as_str(), line))
            else {
                return Err(bad(format!(
                    "args: `{key}`: {label}: no ambiguous use of `{name}` there"
                )));
            };
            let text = texts.get(path).map(String::as_str).unwrap_or_default();
            // the hash of the line: a line that changed since the agent saw it is not the one it answered
            File::new(path, text, checkout).definition(&place.lines, &[])?;
            if key == "skip" {
                continue;
            }
            at.entry(path.to_owned())
                .or_default()
                .entry(line)
                .or_default()
                .extend(cols);
        }
    }
    let others = other_files(name, &foreign);
    if !ambiguous.is_empty() {
        return Err(unanswered(
            name, proven, &ambiguous, texts, &others, checkout,
        ));
    }
    Ok(Answered { at, others })
}

/// The changes that make RENAME over TEXTS, the files of the sites of FOUND.
pub(super) fn plan(
    texts: &BTreeMap<String, String>,
    found: &Found,
    rename: &Rename,
    checkout: &Checkout,
) -> villa::Result<(Vec<Change>, Renamed)> {
    let name = found.def.name.as_str();
    let Answered { mut at, others } = answered(
        texts,
        &found.sites,
        name,
        &rename.include,
        &rename.skip,
        checkout,
    )?;
    at.entry(rename.def.path.clone())
        .or_default()
        .entry(found.line)
        .or_default()
        .insert(found.col);
    let mut changes = Vec::new();
    let mut done = Renamed {
        from: name.to_owned(),
        to: rename.to.clone(),
        files: BTreeMap::new(),
        shown: Vec::new(),
        others,
        by: None,
    };
    for (path, lines) in &mut at {
        let Some(text) = texts.get(path) else {
            return Err(bad(format!("{path}: no such file")));
        };
        for (i, line) in text.lines().enumerate() {
            let cols = spans_at(line, &found.def);
            if !cols.is_empty() {
                lines.entry(i as u32 + 1).or_default().extend(cols);
            }
        }
        let file = File::new(path, text, checkout);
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
        done.files.insert(path.clone(), hits.len());
        file.blocks(&hits, &mut changes, &mut done.shown);
    }
    Ok((changes, done))
}

#[cfg(test)]
mod tests;
