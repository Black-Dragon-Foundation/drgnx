//! `change move` of a definition that is not Rust, composed of what the language server and the grammar say, with no
//! language named: the top-level statement of the definition goes to the end of the target, and the server's own import
//! actions run over the new texts. It is written only when each of these holds: each name in the moved text reaches the
//! definition that it reached before; the two files do not import each other; each use reaches the new definition; no
//! file has a problem that it did not have; and each string or document that names the old module is answered. A
//! question with no answer refuses the move. The order in which imports run is not proven.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hefill::handle::line_hash;
use hefill::ledger::Sent;
use hrafn::chunk::parts::{Part, Want};
use hrafn::resolve::{AmbiguousWhy, Site};

use super::super::imports::change_of;
use super::super::moving::Move;
use super::super::rename::{Answered, answered, bad};
use super::lists::{Proven, look, proven};
use super::{ASKED_MAX, Def, Prover, View, sourced};
use super::{Seat, Service};
use crate::host::{ServerAsk, ServerPlace, ServerWhat};

/// Where a definition is, in a form that stays the same when lines move.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Spot {
    /// Inside the moved text: its line there and its column.
    Moved(u32, u32),
    /// The file, the text of its line (its number where the file is not one of the view) and the column.
    At(PathBuf, String, u32),
}

/// A place in a text that names the old module, and what the new one is named there.
struct Named {
    path: String,
    line: u32,
    col: u32,
    old: String,
    new: String,
}

/// Where the moved text stands in a file: its path, first line (from 1) and count of lines.
#[derive(Clone, Copy)]
struct Block<'a> {
    path: &'a str,
    first: u32,
    lines: u32,
}

impl Block<'_> {
    fn holds(&self, path: &str, line: u32) -> bool {
        path == self.path && (self.first..self.first + self.lines).contains(&line)
    }
}

/// The line and the column, both from 1, of byte AT of TEXT.
fn line_col(text: &str, at: usize) -> (u32, u32) {
    let head = text.get(..at).unwrap_or(text);
    let line = head.matches('\n').count() as u32 + 1;
    let col = at - head.rfind('\n').map_or(0, |i| i + 1);
    (line, col as u32 + 1)
}

fn line_of_text(text: &str, line: u32) -> &str {
    text.split_inclusive('\n')
        .nth(line.saturating_sub(1) as usize)
        .unwrap_or_default()
}

/// The byte where the line of NEW starts that is the line LINE of OLD: the same text, the same one of its kind.
fn same_line(old: &str, line: u32, new: &str) -> Option<usize> {
    let text = line_of_text(old, line).trim_end_matches('\n');
    let like = |l: &str| l.trim_end_matches('\n') == text;
    let before = old.split_inclusive('\n').take(line as usize - 1);
    let skip = before.filter(|l| like(l)).count();
    let mut at = 0;
    let starts = new.split_inclusive('\n').map(|l| {
        let start = at;
        at += l.len();
        (start, l)
    });
    starts
        .filter(|(_, l)| like(l))
        .nth(skip)
        .map(|(start, _)| start)
}

/// The names of the module of the file FROM, each with what it becomes for TO; with the definition NAME joined to it.
fn forms(from: &str, to: &str, name: &str) -> Vec<(String, String)> {
    let parts = |p: &str| -> Vec<String> {
        let stem = Path::new(p).with_extension("");
        let stem = stem.to_string_lossy();
        stem.split('/').map(str::to_owned).collect()
    };
    let (old, new) = (parts(from), parts(to));
    let tail = |of: &[String], k: usize, sep: &str| of[of.len() - k.min(of.len())..].join(sep);
    let mut out = vec![(from.to_owned(), to.to_owned())];
    let dirs = (&old[..old.len() - 1], &new[..new.len() - 1]);
    for sep in [".", "/", "::", "\\"] {
        for k in 2..=old.len() {
            out.push((tail(&old, k, sep), tail(&new, k, sep)));
        }
        for join in [".", ":", "::", "#"] {
            let named = |m: String| {
                if m.is_empty() {
                    name.to_owned()
                } else {
                    format!("{m}{join}{name}")
                }
            };
            for k in 1..=old.len() {
                out.push((named(tail(&old, k, sep)), named(tail(&new, k, sep))));
            }
            // a package that gives the name out again
            for k in 1..=dirs.0.len() {
                out.push((named(tail(dirs.0, k, sep)), named(tail(dirs.1, k, sep))));
            }
        }
    }
    // a module of one part is named by a whole string that holds it
    if let ([old], Some(new)) = (old.as_slice(), new.last()) {
        for quote in ['"', '\''] {
            out.push((
                format!("{quote}{old}{quote}"),
                format!("{quote}{new}{quote}"),
            ));
        }
    }
    // the longest first: a shorter one inside it is not a second place
    out.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.cmp(b)));
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// The places of TEXT, the file PATH, that hold one of FORMS as a whole word.
fn named_in(path: &str, text: &str, forms: &[(String, String)]) -> Vec<Named> {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut out: Vec<Named> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut taken: Vec<(usize, usize)> = Vec::new();
        for (old, new) in forms {
            for (at, _) in line.match_indices(old.as_str()) {
                let end = at + old.len();
                let quoted = old.starts_with(['"', '\'']);
                let inside = !quoted
                    && (word(line[..at].chars().next_back()) || word(line[end..].chars().next()));
                if inside || taken.iter().any(|&(a, z)| at < z && a < end) {
                    continue;
                }
                taken.push((at, end));
                out.push(Named {
                    path: path.to_owned(),
                    line: i as u32 + 1,
                    col: at as u32 + 1,
                    old: old.clone(),
                    new: new.clone(),
                });
            }
        }
    }
    out
}

/// What the server says of the definition at (LINE, COL) of the file REL over the texts OVER.
async fn defined<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    rel: &str,
    (line, col): (u32, u32),
    over: &Arc<BTreeMap<PathBuf, String>>,
) -> villa::Result<Vec<ServerPlace>> {
    let said = f
        .said(ServerAsk {
            root: seat.root.clone(),
            path: seat.root.join(rel),
            line: line - 1,
            column: col - 1,
            what: ServerWhat::Definition,
            texts: over.clone(),
        })
        .await
        .map_err(|e| villa::Error::new(e.kind(), format!("{}. Nothing is changed", e.message())))?;
    Ok(said.places)
}

/// PLACES as spots, with the texts TEXTS and the moved text at BLOCK.
fn spots(
    seat: &Seat,
    places: &[ServerPlace],
    texts: &BTreeMap<String, String>,
    block: Block<'_>,
) -> BTreeSet<Spot> {
    places
        .iter()
        .map(|p| {
            let line = p.line + 1;
            let rel = p.path.strip_prefix(&seat.root).ok().and_then(Path::to_str);
            match rel.and_then(|r| texts.get(r).map(|t| (r, t))) {
                Some((r, _)) if block.holds(r, line) => Spot::Moved(line - block.first, p.column),
                Some((_, t)) => {
                    let held = line_of_text(t, line).trim_end().to_owned();
                    Spot::At(p.path.clone(), held, p.column)
                }
                None => Spot::At(p.path.clone(), line.to_string(), p.column),
            }
        })
        .collect()
}

/// The list that WANT asks for of the whole TEXT of the file REL.
async fn listed<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    rel: &str,
    text: &str,
    at: (u32, u32),
    want: Want,
) -> villa::Result<Part> {
    let looked = look(f, seat, rel, text, at, want).await?;
    let part = looked
        .part
        .ok_or_else(|| bad(format!("{rel}: its grammar does not say what stands there")))?;
    Ok(part)
}

/// Whether an import of the file FROM, with the text TEXT, reaches the file TO. An import that the server says nothing
/// of refuses: the cycle cannot be judged.
async fn imports_reach<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    (from, text): (&str, &str),
    to: &str,
    over: &Arc<BTreeMap<PathBuf, String>>,
) -> villa::Result<bool> {
    let part = listed(f, seat, from, text, (1, 1), Want::Imports).await?;
    let cycle = "whether the two files would import each other is not known";
    if let Some(why) = part.unfit {
        return Err(bad(format!("{from}: {cycle}: {why}")));
    }
    if part.items.len() > ASKED_MAX {
        return Err(bad(format!(
            "{from}: {cycle}: it imports more than {ASKED_MAX} names"
        )));
    }
    let target = seat.root.join(to);
    for (start, _) in part.items {
        let at = line_col(text, start);
        let places = defined(f, seat, from, at, over).await?;
        if places.is_empty() {
            let line = line_of_text(text, at.0).trim();
            return Err(bad(format!(
                "{from}:{}: {cycle}: the language server does not say where `{line}` goes",
                at.0
            )));
        }
        if places.iter().any(|p| p.path == target) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The problems that the server has of the file REL over OVER, each with its line from 1.
async fn problems_of<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    rel: &str,
    over: &Arc<BTreeMap<PathBuf, String>>,
) -> villa::Result<Vec<(u32, String)>> {
    let said = f
        .said(ServerAsk {
            root: seat.root.clone(),
            path: seat.root.join(rel),
            line: 0,
            column: 0,
            what: ServerWhat::Problems,
            texts: over.clone(),
        })
        .await
        .map_err(|e| villa::Error::new(e.kind(), format!("{}. Nothing is changed", e.message())))?;
    Ok(said
        .places
        .into_iter()
        .map(|p| (p.line + 1, p.text))
        .collect())
}

/// The first problem of NOW that ALLOWED does not have, each of ALLOWED standing for one.
fn new_problem(now: Vec<(u32, String)>, mut allowed: Vec<String>) -> Option<(u32, String)> {
    now.into_iter()
        .find(|(_, text)| match allowed.iter().position(|a| a == text) {
            Some(i) => {
                allowed.swap_remove(i);
                false
            }
            None => true,
        })
}

/// The texts of FILES as the session has them, and those that could not be read.
async fn all_texts(
    svc: &Service,
    seat: &Seat,
    files: &[String],
) -> villa::Result<(BTreeMap<String, String>, Vec<String>)> {
    let overlay = svc.overlay_files(seat).await?;
    let mut laid: BTreeMap<String, Option<String>> =
        overlay.into_iter().map(|c| (c.path, c.after)).collect();
    let (root, files) = (seat.root.clone(), files.to_vec());
    let read = crate::clock::blocking(move |b| {
        let (mut texts, mut unread) = (BTreeMap::new(), Vec::new());
        for path in files {
            let text = match laid.remove(&path) {
                Some(None) => continue,
                Some(Some(text)) => Some(text),
                None => eitri::read_string(b, &root.join(&path), super::super::FILE_MAX).ok(),
            };
            match text {
                Some(text) => {
                    texts.insert(path, text);
                }
                None => unread.push(path),
            }
        }
        (texts, unread)
    })
    .await?;
    Ok(read)
}

/// The strings and documents that name the old module, with the bare places of the name that only stand in the answer.
async fn strings<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    texts: &BTreeMap<String, String>,
    view: &View,
    forms: &[(String, String)],
) -> villa::Result<Vec<Named>> {
    let mut out = Vec::new();
    for (path, text) in texts {
        for named in named_in(path, text, forms) {
            // in a file of the server's language only a string counts: the code is the server's to prove
            if view.texts.contains_key(path) {
                let at = (named.line, named.col);
                let looked = look(f, seat, path, text, at, Want::Quiet).await?;
                if !looked.part.is_some_and(|p| !p.member) {
                    continue;
                }
            }
            out.push(named);
        }
    }
    Ok(out)
}

/// `change move` of MOVING, a definition that is not Rust. It writes all files of the move, or none.
pub(in super::super) async fn composed<P: Prover + ?Sized>(
    f: &P,
    svc: &Service,
    seat: &Seat,
    moving: &Move,
    files: &[String],
    seen: &[Sent],
) -> villa::Result<String> {
    let (path, to) = (moving.def.path.as_str(), moving.to.as_str());
    if path == to {
        return Err(bad("the definition is in this file"));
    }
    let at = (&moving.def, moving.name.as_deref());
    let Proven {
        server,
        view,
        def,
        uses,
        open,
    } = proven(f, svc, seat, at, files, seen).await?;
    let Some(target) = view.texts.get(to).cloned() else {
        return Err(bad(format!(
            "{to}: not a file of the language server {server} that this session may change: make it first (an empty \
             file is enough)"
        )));
    };
    let source = view.texts.get(path).cloned().unwrap_or_default();
    let places: Vec<String> = uses
        .iter()
        .map(|(rel, line, _)| format!("{rel}:{line}"))
        .collect();
    let refused = |why: String| {
        let places = places.join(", ");
        bad(format!(
            "{why}. Nothing is written. The places that use `{}`: {places}",
            def.name
        ))
    };
    let Def { line, col, .. } = def;
    let unit = listed(f, seat, path, &source, (line, col), Want::Unit).await?;
    if let Some(why) = &unit.unfit {
        return Err(refused(format!("{path}:{line}: {why}")));
    }
    let moved = source[unit.start..unit.end].to_owned();
    let moved = if moved.ends_with('\n') {
        moved
    } else {
        format!("{moved}\n")
    };
    let block = Block {
        path,
        first: line_col(&source, unit.start).0,
        lines: moved.lines().count() as u32,
    };
    // a use in the target would stand above the definition
    for (rel, l, c) in &uses {
        if rel == to {
            let looked = look(f, seat, to, &target, (*l, *c), Want::Args).await?;
            if !looked.import {
                return Err(refused(format!(
                    "{to}:{l}: the target uses it above the end, where the definition would stand"
                )));
            }
        }
    }

    // strings, documents, and code places that the server does not speak of
    let (texts, unread) = all_texts(svc, seat, files).await?;
    let names = forms(path, to, &def.name);
    let named = strings(f, seat, &texts, &view, &names).await?;
    let mut sites: Vec<Site> = named
        .iter()
        .map(|n| Site::Ambiguous {
            path: n.path.clone(),
            line: n.line,
            col: n.col,
            why: AmbiguousWhy::Named,
        })
        .collect();
    let mut bare = BTreeSet::new();
    for site in open {
        let Site::Ambiguous {
            path: rel,
            line: l,
            col: c,
            why,
        } = site
        else {
            continue;
        };
        if block.holds(&rel, l) || named.iter().any(|n| n.path == rel && n.line == l) {
            continue;
        }
        let text = view.texts.get(&rel).map(String::as_str).unwrap_or_default();
        let looked = look(f, seat, &rel, text, (l, c), Want::Quiet).await?;
        if looked.part.is_some() {
            bare.insert(format!("{rel}:{l}@{}", line_hash(line_of_text(text, l))));
        } else {
            sites.push(Site::Ambiguous {
                path: rel,
                line: l,
                col: c,
                why,
            });
        }
    }
    let Answered { at: included, .. } = answered(
        &texts,
        &sites,
        &def.name,
        &moving.include,
        &moving.skip,
        &seat.checkout,
    )?;
    let mut rewrites = Vec::new();
    for (rel, lines) in &included {
        for (&l, cols) in lines {
            for &c in cols {
                let found = named
                    .iter()
                    .find(|n| &n.path == rel && n.line == l && n.col == c);
                let Some(found) = found else {
                    return Err(refused(format!(
                        "{rel}:{l}: `include` rewrites only the module's name in a string or a document: change that \
                         use first, or put it in `skip`"
                    )));
                };
                rewrites.push(found);
            }
        }
    }

    // the names in the moved text, as the server knows them now
    if unit.items.len() > ASKED_MAX {
        return Err(refused(format!(
            "the moved text has {} names, and at most {ASKED_MAX} are proven",
            unit.items.len()
        )));
    }
    let mut before = Vec::new();
    for &(start, end) in &unit.items {
        let found = defined(f, seat, path, line_col(&source, start), &view.over).await?;
        let name = &source[start..end];
        if found.is_empty() {
            return Err(refused(format!(
                "`{name}` in the moved text: the language server does not say where it is defined"
            )));
        }
        before.push((start, name, spots(seat, &found, &view.texts, block)));
    }

    // the new texts
    let head = &source[..unit.start];
    let mut tail = &source[unit.end..];
    if head.is_empty() || head.ends_with("\n\n") {
        tail = tail.trim_start_matches('\n');
    }
    let cut = format!("{head}{tail}");
    let grown = if target.trim().is_empty() {
        moved.clone()
    } else {
        format!("{}\n\n{moved}", target.trim_end_matches('\n'))
    };
    let mut over = (*view.over).clone();
    over.insert(seat.root.join(path), cut.clone());
    over.insert(seat.root.join(to), grown.clone());
    let mut order = vec![(path, cut), (to, grown)];
    let others: BTreeSet<&str> = uses
        .iter()
        .map(|(rel, ..)| rel.as_str())
        .filter(|rel| *rel != path && *rel != to)
        .collect();
    for rel in others {
        let text = view.texts.get(rel).cloned().unwrap_or_default();
        over.insert(seat.root.join(rel), text.clone());
        order.push((rel, text));
    }
    let mut new: BTreeMap<String, String> = BTreeMap::new();
    for (rel, text) in order {
        let after = sourced(f, seat, rel, &text, &mut over).await?;
        new.insert(rel.to_owned(), after);
    }
    let over = Arc::new(over);
    let grown = new.get(to).cloned().unwrap_or_default();
    let Some(stands) = grown.rfind(&moved) else {
        return Err(refused(format!(
            "{to}: the language server's import change rewrites the moved text"
        )));
    };
    let now = Block {
        path: to,
        first: line_col(&grown, stands).0,
        lines: block.lines,
    };
    let mut after_texts = view.texts.clone();
    after_texts.extend(new.clone());

    for (start, name, was) in before {
        let at = line_col(&grown, stands + start - unit.start);
        let found = defined(f, seat, to, at, &over).await?;
        if spots(seat, &found, &after_texts, now) != was {
            return Err(refused(format!(
                "`{name}` in the moved text does not reach in {to} what it reaches in {path}; a name of {path} that \
                 the target cannot import is one reason"
            )));
        }
    }
    if imports_reach(f, seat, (to, &grown), path, &over).await? {
        let cut = new.get(path).cloned().unwrap_or_default();
        if imports_reach(f, seat, (path, &cut), to, &over).await? {
            return Err(refused(format!("{path} and {to} would import each other")));
        }
    }

    // each use reaches the new definition
    let new_def = ServerPlace {
        path: seat.root.join(to),
        line: now.first - 1 + (line - block.first),
        column: col - 1,
        end_line: 0,
        end_column: 0,
        text: String::new(),
    };
    if uses.len() > ASKED_MAX {
        return Err(refused(format!(
            "at most {ASKED_MAX} uses are proven after the move"
        )));
    }
    for (rel, l, c) in &uses {
        if block.holds(rel, *l) || rel == to {
            continue;
        }
        let old = view.texts.get(rel).map(String::as_str).unwrap_or_default();
        if look(f, seat, rel, old, (*l, *c), Want::Args).await?.import {
            continue;
        }
        let text = new.get(rel).map(String::as_str).unwrap_or_default();
        let found = match same_line(old, *l, text) {
            Some(start) => {
                let at = (line_col(text, start).0, *c);
                defined(f, seat, rel, at, &over).await?
            }
            None => Vec::new(),
        };
        let reaches = |p: &ServerPlace| {
            (&p.path, p.line, p.column) == (&new_def.path, new_def.line, new_def.column)
        };
        if found.is_empty() || !found.iter().all(reaches) {
            return Err(refused(format!(
                "{rel}:{l}: this use would not reach the definition in {to}"
            )));
        }
    }

    // no file has a problem that it did not have
    let mut had: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for rel in new.keys() {
        for (l, text) in problems_of(f, seat, rel, &view.over).await? {
            let file = if block.holds(rel, l) { to } else { rel };
            had.entry(file).or_default().push(text);
        }
    }
    for rel in new.keys() {
        let found = problems_of(f, seat, rel, &over).await?;
        let allowed = had.get(rel.as_str()).cloned().unwrap_or_default();
        if let Some((l, text)) = new_problem(found, allowed) {
            return Err(refused(format!("{rel}:{l}: a new problem: {text}")));
        }
    }

    // the rewrites of strings and documents, each on the line that it was answered for
    let mut edits: BTreeMap<String, Vec<(usize, &Named)>> = BTreeMap::new();
    for n in rewrites {
        let old = texts.get(&n.path).map(String::as_str).unwrap_or_default();
        let (file, start) = if block.holds(&n.path, n.line) {
            let start: usize = old
                .split_inclusive('\n')
                .take(n.line as usize - 1)
                .map(str::len)
                .sum();
            (to, Some(stands + start - unit.start))
        } else {
            let text = new.get(&n.path).map_or(old, String::as_str);
            (n.path.as_str(), same_line(old, n.line, text))
        };
        let Some(start) = start else {
            return Err(refused(format!(
                "{}:{}: the language server's import change rewrites this line: put it in `skip`",
                n.path, n.line
            )));
        };
        edits
            .entry(file.to_owned())
            .or_default()
            .push((start + n.col as usize - 1, n));
    }
    for (file, mut list) in edits {
        let text = new
            .entry(file.clone())
            .or_insert_with(|| texts.get(&file).cloned().unwrap_or_default());
        list.sort_by_key(|e| std::cmp::Reverse(e.0));
        for (at, n) in list {
            text.replace_range(at..at + n.old.len(), &n.new);
        }
    }

    let mut held = BTreeMap::new();
    let mut changes = Vec::new();
    for (rel, after) in &new {
        let was = view.texts.get(rel).or_else(|| texts.get(rel));
        let was = was.cloned().unwrap_or_default();
        if *after != was {
            changes.push(change_of(rel, &was, after));
            held.insert(rel.clone(), was);
        }
    }
    let written: Vec<String> = held.keys().cloned().collect();
    f.door(&seat.root, written.clone()).await.map_err(bad)?;
    svc.overlay_proven(seat, held, changes).await?;
    let mut out = format!(
        "`{}` moved from {path} to {to}, proven by the language server {server}; {} files in your overlay: {}\n",
        def.name,
        written.len(),
        written.join(", ")
    );
    if !bare.is_empty() {
        let bare: Vec<String> = bare.into_iter().collect();
        out.push_str(&format!(
            "Comments and strings with the bare name, not changed: {}\n",
            bare.join(", ")
        ));
    }
    if !unread.is_empty() {
        out.push_str(&format!(
            "Not read for strings (binary or too large): {}\n",
            unread.join(", ")
        ));
    }
    out.push_str(
        "Side effects of the order in which imports run are not proven. Then `tx check`.\n",
    );
    Ok(out)
}
