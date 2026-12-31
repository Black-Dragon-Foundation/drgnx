//! The proof of a change by the language server of the file (plan `2026-12-24-language-servers.md`, batch 3). Where a
//! server can run it is the only proof: one that is not ready, has ended or answers with a part gives a refusal. A
//! place that holds the name and that the server does not speak of is open, and the agent answers it. Where no server
//! can run, Rust keeps its built rules, and every other language lists each place as open.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hattr::host::Boxed;
use hefill::ledger::Sent;
use hrafn::chunk::ParserSet;
use hrafn::resolve::{AmbiguousWhy, Site, defs_in};

use super::Seat;
use super::check::{Changed, Problem, Verdict, changed_lines};
use super::rename::{Answered, Rename, Renamed, answered, bad, def_line, def_names, words_at};
use super::replace::{File, Hit, Place};
use crate::host::{Host, Refusals, ServerAsk, ServerPlace, ServerSaid, ServerWhat};
use crate::streams::Service;

mod composed;
mod lists;
pub(super) use composed::composed as move_composed;
pub(super) use lists::signature;

#[cfg(test)]
mod tests;

/// What a proof asks of the hub: a part of [`Host`], so that a test gives the answers of a server.
pub(super) trait Prover: Sync {
    fn here<'a>(&'a self, root: &'a Path, path: &'a Path) -> Boxed<'a, Result<String, String>>;
    fn said<'a>(&'a self, ask: ServerAsk) -> Boxed<'a, villa::Result<ServerSaid>>;
    /// Why each of PATHS is kept from an agent, in their order.
    fn kept_out<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Refusals>>;
    fn parsers(&self) -> Arc<ParserSet>;
    /// The door of the hub's writes for each of PATHS, relative to ROOT.
    fn door<'a>(&'a self, root: &'a Path, paths: Vec<String>) -> Boxed<'a, Result<(), String>>;
}

impl<'h> Prover for dyn Host + 'h {
    fn here<'a>(&'a self, root: &'a Path, path: &'a Path) -> Boxed<'a, Result<String, String>> {
        self.server_here(root, path)
    }
    fn said<'a>(&'a self, ask: ServerAsk) -> Boxed<'a, villa::Result<ServerSaid>> {
        self.server_ask(ask)
    }
    fn kept_out<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Refusals>> {
        self.agent_refusals(paths)
    }
    fn parsers(&self) -> Arc<ParserSet> {
        self.parser_set()
    }
    fn door<'a>(&'a self, root: &'a Path, paths: Vec<String>) -> Boxed<'a, Result<(), String>> {
        Box::pin(super::door::paths(self, root, paths))
    }
}

/// The most places with the name that a call asks the server about, one question each.
const ASKED_MAX: usize = 200;

/// The place of a definition: its name, and the line and column (from 1) of the name.
struct Def {
    name: String,
    line: u32,
    col: u32,
    /// The names that the file defines.
    names: BTreeSet<String>,
}

/// What a call works over: the files of the def's language that the agent may read, with their texts as its session
/// has them, and the texts that lie over the disk for the server.
struct View {
    texts: BTreeMap<String, String>,
    over: Arc<BTreeMap<PathBuf, String>>,
}

/// The files of FILES that have the server of DEF (with no server: that have its extension), and the texts of SEAT's
/// overlay for the server. Refused while the overlay deletes one of them: the server still reads it from the disk.
async fn view<P: Prover + ?Sized>(
    f: &P,
    svc: &Service,
    seat: &Seat,
    files: &[String],
    def: &str,
    server: Option<&str>,
) -> villa::Result<View> {
    let overlay = svc.overlay_files(seat).await?;
    let ext = |p: &str| Path::new(p).extension().map(|e| e.to_owned());
    let mut alike: BTreeMap<Option<std::ffi::OsString>, bool> = BTreeMap::new();
    alike.insert(ext(def), true);
    for path in files.iter().chain(overlay.iter().map(|c| &c.path)) {
        let kind = ext(path);
        if let std::collections::btree_map::Entry::Vacant(entry) = alike.entry(kind) {
            let same = match server {
                Some(server) => {
                    let abs = seat.root.join(path);
                    f.here(&seat.root, &abs).await.as_deref() == Ok(server)
                }
                None => false,
            };
            entry.insert(same);
        }
    }
    let same = |p: &str| alike.get(&ext(p)) == Some(&true);
    let allowed: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    if let Some(path) = server.and(deleted(&overlay, &same)) {
        return Err(bad(format!(
            "your overlay deletes {path}, and the language server still reads it from the disk: `tx commit` it or \
             discard it first"
        )));
    }
    let mut over = BTreeMap::new();
    let mut laid: BTreeMap<&str, &str> = BTreeMap::new();
    for c in &overlay {
        if let Some(text) = &c.after
            && allowed.contains(c.path.as_str())
        {
            laid.insert(&c.path, text);
            over.insert(seat.root.join(&c.path), text.clone());
        }
    }
    let wanted: Vec<String> = files.iter().filter(|p| same(p)).cloned().collect();
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    let mut read = Vec::new();
    for path in wanted {
        match laid.get(path.as_str()) {
            Some(text) => {
                texts.insert(path, (*text).to_owned());
            }
            None => read.push(path),
        }
    }
    let root = seat.root.clone();
    let disk = crate::clock::blocking(move |b| {
        read.into_iter()
            .filter_map(|p| {
                let text = eitri::read_string(b, &root.join(&p), super::FILE_MAX).ok()?;
                Some((p, text))
            })
            .collect::<Vec<_>>()
    })
    .await?;
    texts.extend(disk);
    Ok(View {
        texts,
        over: Arc::new(over),
    })
}

/// The first file of the server's language (SAME) that OVERLAY deletes.
fn deleted<'a>(overlay: &'a [Changed], same: &impl Fn(&str) -> bool) -> Option<&'a str> {
    let gone = overlay.iter().find(|c| c.after.is_none() && same(&c.path));
    gone.map(|c| c.path.as_str())
}

/// The file REL of VIEW, for its lines.
fn file_of<'a>(view: &'a View, seat: &'a Seat, rel: &'a str) -> File<'a> {
    let text = view.texts.get(rel).map(String::as_str).unwrap_or_default();
    File::new(rel, text, &seat.checkout)
}

/// The definition that PLACE names in VIEW, by the proof of its place and the grammar.
async fn definition<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    view: &View,
    (place, held): (&Place, Option<&str>),
    seen: &[Sent],
) -> villa::Result<Def> {
    let path = place.path.clone();
    let Some(text) = view.texts.get(&path).cloned() else {
        return Err(bad(format!("{path}: no such file")));
    };
    let (set, def, held, seen, checkout) = (
        f.parsers(),
        place.clone(),
        held.map(str::to_owned),
        seen.to_vec(),
        seat.checkout.clone(),
    );
    crate::clock::blocking(move |b| {
        File::new(&def.path, &text, &checkout).definition(&def.lines, &seen)?;
        let (line, name, _) = def_line(b, &set, &text, &def, held.as_deref(), &checkout)?;
        let at = text.lines().nth(line.saturating_sub(1) as usize);
        let names = if def.path.ends_with(".rs") {
            def_names(&text)
        } else {
            let last = u32::try_from(text.lines().count()).unwrap_or(u32::MAX);
            let all = defs_in(b, &set, &def.path, &text, 1, last)?;
            all.into_iter().map(|d| d.name).collect()
        };
        let found = name.and_then(|name| {
            let col = words_at(at?, &name).first().copied()?;
            Some(Def {
                name,
                line,
                col,
                names,
            })
        });
        found.ok_or_else(|| {
            bad(format!(
                "args: `def`: {}:{line} has no definition that this op takes",
                def.path
            ))
        })
    })
    .await?
}

/// The question WHAT of the server about the place (LINE, COL), both from 1, of the file PATH.
async fn ask<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    view: &View,
    path: &str,
    (line, col): (u32, u32),
    what: ServerWhat,
) -> villa::Result<ServerSaid> {
    f.said(ServerAsk {
        root: seat.root.clone(),
        path: seat.root.join(path),
        line: line - 1,
        column: col - 1,
        what,
        texts: view.over.clone(),
    })
    .await
    .map_err(|e| villa::Error::new(e.kind(), format!("{}. Nothing is changed", e.message())))
}

/// The places of VIEW that hold the name of DEF and are not in DONE, each with why it is not proven. With a server each
/// gets a definition question: another definition makes it no use, silence proves nothing.
async fn open_places<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    view: &View,
    path: &str,
    def: &Def,
    server: Option<&str>,
    done: &[ServerPlace],
) -> villa::Result<Vec<Site>> {
    let covered = |rel: &str, line: u32, col: u32| {
        let abs = seat.root.join(rel);
        done.iter().any(|p| {
            p.path == abs
                && (p.line, p.column) <= (line - 1, col - 1)
                && (line - 1, col - 1) < (p.end_line, p.end_column)
        })
    };
    let mut left = Vec::new();
    for (rel, text) in &view.texts {
        for (i, line) in text.lines().enumerate() {
            let n = i as u32 + 1;
            for col in words_at(line, &def.name) {
                if !covered(rel, n, col) {
                    left.push((rel.clone(), n, col));
                }
            }
        }
    }
    let target = seat.root.join(path);
    let mut sites = Vec::new();
    for (asked, (rel, line, col)) in left.into_iter().enumerate() {
        let why = if server.is_none() {
            AmbiguousWhy::NoServer
        } else if asked >= ASKED_MAX {
            AmbiguousWhy::ServerLimit
        } else {
            let said = ask(f, seat, view, &rel, (line, col), ServerWhat::Definition).await?;
            let here = |p: &ServerPlace| {
                p.path == target && p.line == def.line - 1 && p.column == def.col - 1
            };
            if said.places.is_empty() {
                AmbiguousWhy::ServerSilent
            } else if said.places.iter().any(here) {
                AmbiguousWhy::NotRenamed
            } else {
                // the server says that the name there is something else
                continue;
            }
        };
        sites.push(Site::Ambiguous {
            path: rel,
            line,
            col,
            why,
        });
    }
    Ok(sites)
}

/// The edits of a server as hits of the texts of VIEW, by file and first byte; each must lie in a file of the view,
/// hold the old name, and be over the text that the server saw.
fn hits_of(
    seat: &Seat,
    view: &View,
    name: &str,
    said: &ServerSaid,
) -> villa::Result<BTreeMap<(String, usize), Hit>> {
    let rel = |p: &Path| {
        let rel = p.strip_prefix(&seat.root).ok().and_then(Path::to_str);
        rel.filter(|r| view.texts.contains_key(*r))
            .map(str::to_owned)
            .ok_or_else(|| {
                bad("the language server renames a file that this session may not change")
            })
    };
    for (path, mark) in &said.marks {
        let rel = rel(path)?;
        let now = view.texts.get(&rel).map(|t| eitri::text_mark(t));
        if now.as_deref() != Some(mark) {
            return Err(villa::Error::conflict(format!(
                "{rel} changed while the language server was asked: call again. Nothing is changed"
            )));
        }
    }
    let mut out = BTreeMap::new();
    for p in &said.places {
        let rel = rel(&p.path)?;
        let text = view.texts.get(&rel).map(String::as_str).unwrap_or_default();
        let file = File::new(&rel, text, &seat.checkout);
        let from = file.start_of(p.line as usize + 1) + p.column as usize;
        let to = file.start_of(p.end_line as usize + 1) + p.end_column as usize;
        if !text.get(from..to).is_some_and(|old| old.contains(name)) {
            return Err(bad(format!(
                "{rel}:{}: the language server changes a text there that does not hold `{name}`",
                p.line + 1
            )));
        }
        let hit = Hit {
            from,
            to,
            new: p.text.clone(),
        };
        out.insert((rel, from), hit);
    }
    Ok(out)
}

/// The uses of the Rust definition that PLACE names, as its language server knows them, with the server's id: its
/// references, and each other place with the name as an open one. None: no server can run, so the built rules decide.
pub(super) async fn sites<P: Prover + ?Sized>(
    f: &P,
    svc: &Service,
    seat: &Seat,
    (place, held): (&Place, Option<&str>),
    files: &[String],
    seen: &[Sent],
) -> villa::Result<Option<(Vec<Site>, String)>> {
    let path = place.path.as_str();
    let Ok(server) = f.here(&seat.root, &seat.root.join(path)).await else {
        return Ok(None);
    };
    let view = view(f, svc, seat, files, path, Some(&server)).await?;
    let def = definition(f, seat, &view, (place, held), seen).await?;
    let said = ask(
        f,
        seat,
        &view,
        path,
        (def.line, def.col),
        ServerWhat::References,
    )
    .await?;
    if said.places.is_empty() {
        return Err(bad("the language server knows no place of this definition"));
    }
    let mut sites = Vec::new();
    for p in &said.places {
        let rel = p.path.strip_prefix(&seat.root).ok().and_then(Path::to_str);
        let Some(rel) = rel.filter(|r| view.texts.contains_key(*r)) else {
            return Err(bad(
                "the language server names a use in a file that this session may not change",
            ));
        };
        // the definition itself is not a use
        if rel == path && p.line == def.line - 1 && p.column == def.col - 1 {
            continue;
        }
        sites.push(Site::Proven {
            path: rel.to_owned(),
            line: p.line + 1,
            col: p.column + 1,
        });
    }
    let mut covered = said.places;
    let target = seat.root.join(path);
    if !covered
        .iter()
        .any(|p| p.path == target && p.line == def.line - 1 && p.column == def.col - 1)
    {
        covered.push(ServerPlace {
            path: target,
            line: def.line - 1,
            column: def.col - 1,
            end_line: def.line - 1,
            end_column: def.col,
            text: String::new(),
        });
    }
    sites.extend(open_places(f, seat, &view, path, &def, Some(&server), &covered).await?);
    Ok(Some((sites, server)))
}

/// The kinds of a server's actions that put missing imports in and take unused ones out. A server with neither (gopls)
/// does both in the last.
const IMPORT_KINDS: [&str; 2] = ["source.addMissingImports", "source.removeUnusedImports"];
const ORGANIZE_KIND: &str = "source.organizeImports";

/// What the language servers do to the imports of the changed files that are not Rust, ready to be written.
#[derive(Default)]
pub(super) struct Pruned {
    /// The text of each file that the servers saw.
    held: BTreeMap<String, String>,
    changes: Vec<hefill::apply::Change>,
    /// The server of each changed file.
    by: BTreeMap<String, String>,
    unpruned: Vec<String>,
}

impl Pruned {
    /// Writes the changes into the overlay of SEAT and says them in DONE.
    pub(super) async fn write<P: Prover + ?Sized>(
        self,
        f: &P,
        svc: &Service,
        seat: &Seat,
        done: &mut super::imports::Imported,
    ) -> villa::Result<()> {
        done.unpruned.extend(self.unpruned);
        if self.changes.is_empty() {
            return Ok(());
        }
        let paths: Vec<String> = self.held.keys().cloned().collect();
        f.door(&seat.root, paths).await.map_err(bad)?;
        svc.overlay_proven(seat, self.held, self.changes).await?;
        for (path, server) in self.by {
            let what = format!("imports changed by the language server {server}");
            done.files.entry(path).or_default().push(what);
        }
        Ok(())
    }
}

/// TEXT of the file REL with the EDITS of a server, which must all be in that file (TARGET) and not overlap.
fn applied(
    seat: &Seat,
    (rel, target): (&str, &Path),
    text: &str,
    edits: &[ServerPlace],
) -> villa::Result<String> {
    let file = File::new(rel, text, &seat.checkout);
    let mut at = Vec::new();
    for p in edits {
        if p.path != target {
            return Err(bad(format!(
                "{rel}: the language server's import change writes another file"
            )));
        }
        let from = file.start_of(p.line as usize + 1) + p.column as usize;
        let to = file.start_of(p.end_line as usize + 1) + p.end_column as usize;
        at.push((from, to, p.text.as_str()));
    }
    at.sort_by_key(|e| (e.0, e.1));
    let mut out = String::new();
    let mut done = 0;
    for (from, to, new) in at {
        let part = (from >= done && to >= from).then(|| text.get(done..from));
        let Some(part) = part.flatten().filter(|_| text.is_char_boundary(to)) else {
            return Err(bad(format!(
                "{rel}: the language server's import changes do not fit the text"
            )));
        };
        out.push_str(part);
        out.push_str(new);
        done = to;
    }
    out.push_str(text.get(done..).unwrap_or_default());
    Ok(out)
}

/// TEXT of the file REL after the import actions of its server over OVER, which takes the new text.
async fn sourced<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    rel: &str,
    before: &str,
    over: &mut BTreeMap<PathBuf, String>,
) -> villa::Result<String> {
    let target = seat.root.join(rel);
    let mut now = before.to_owned();
    for kind in IMPORT_KINDS.iter().chain([&ORGANIZE_KIND]) {
        if *kind == ORGANIZE_KIND && now != before {
            break;
        }
        let ask = ServerAsk {
            root: seat.root.clone(),
            path: target.clone(),
            line: 0,
            column: 0,
            what: ServerWhat::Source((*kind).to_owned()),
            texts: Arc::new(over.clone()),
        };
        let said = f.said(ask).await.map_err(|e| {
            let why = format!("{rel}: {}. Nothing is changed", e.message());
            villa::Error::new(e.kind(), why)
        })?;
        if !said.places.is_empty() {
            now = applied(seat, (rel, &target), &now, &said.places)?;
            over.insert(target.clone(), now.clone());
        }
    }
    Ok(now)
}

/// The imports of each changed file of SEAT that is not Rust, as the source actions of its language server change them.
/// Only what the server gives is written; a file whose server cannot run is named with why.
pub(super) async fn prune<P: Prover + ?Sized>(
    f: &P,
    svc: &Service,
    seat: &Seat,
    files: &[String],
) -> villa::Result<Pruned> {
    let mut out = Pruned::default();
    for c in svc.overlay_files(seat).await? {
        let path = c.path.as_str();
        if c.after.is_none() || path.ends_with(".rs") || !files.contains(&c.path) {
            continue;
        }
        let target = seat.root.join(path);
        let server = match f.here(&seat.root, &target).await {
            Ok(server) => server,
            Err(why) => {
                if !why.is_empty() {
                    out.unpruned.push(format!("{path}: {why}"));
                }
                continue;
            }
        };
        let view = view(f, svc, seat, files, path, Some(&server)).await?;
        let before = view.texts.get(path).cloned().unwrap_or_default();
        let mut over = (*view.over).clone();
        let now = sourced(f, seat, path, &before, &mut over).await?;
        if now == before {
            out.unpruned.push(format!(
                "{path}: the language server {server} offers no change of its imports"
            ));
            continue;
        }
        out.changes
            .push(super::imports::change_of(path, &before, &now));
        out.by.insert(path.to_owned(), server);
        out.held.insert(path.to_owned(), before);
    }
    Ok(out)
}

/// What the language servers say of the changed lines of the files of VERDICT, added to its problems. A server that
/// gives no whole answer now is said in one line: its silence is no pass, and no check waits for one that loads.
pub(super) async fn problems<P: Prover + ?Sized>(
    f: &P,
    svc: &Service,
    seat: &Seat,
    verdict: &mut Verdict,
) -> villa::Result<()> {
    let overlay = svc.overlay_files(seat).await?;
    let paths: Vec<PathBuf> = overlay.iter().map(|c| seat.root.join(&c.path)).collect();
    let kept_out = f.kept_out(paths).await?;
    let mut over = BTreeMap::new();
    for (c, why) in overlay.iter().zip(&kept_out) {
        if let (Some(text), None) = (&c.after, why) {
            over.insert(seat.root.join(&c.path), text.clone());
        }
    }
    let over = Arc::new(over);
    for (c, why) in overlay.iter().zip(kept_out) {
        let (Some(after), None) = (&c.after, why) else {
            continue;
        };
        if !verdict.files.contains(&c.path) {
            continue;
        }
        let abs = seat.root.join(&c.path);
        let server = match f.here(&seat.root, &abs).await {
            Ok(server) => server,
            // silence is no pass: the line says which server, and what turns it on
            Err(why) => {
                if !why.is_empty() {
                    verdict.no_types.push((c.path.clone(), why));
                }
                continue;
            }
        };
        let asked = f
            .said(ServerAsk {
                root: seat.root.clone(),
                path: abs,
                line: 0,
                column: 0,
                what: ServerWhat::Problems,
                texts: over.clone(),
            })
            .await;
        match asked {
            Ok(said) => {
                let near = changed_lines(c.before.as_deref(), after);
                let found = said
                    .places
                    .into_iter()
                    .filter(|p| near.contains(&(p.line + 1)));
                verdict.problems.extend(found.map(|p| Problem::Server {
                    path: c.path.clone(),
                    line: p.line + 1,
                    text: p.text,
                }));
            }
            Err(e) => {
                let why = format!("the language server {server}: {}", e.message());
                verdict.no_types.push((c.path.clone(), why));
            }
        }
    }
    Ok(())
}

/// `change rename` with the language server as the proof. None: no server can run and the file is Rust, so the built
/// rules decide.
pub(super) async fn rename<P: Prover + ?Sized>(
    f: &P,
    svc: &Service,
    seat: &Seat,
    rename: &Rename,
    files: &[String],
    seen: &[Sent],
) -> villa::Result<Option<Renamed>> {
    let path = rename.def.path.as_str();
    let here = f.here(&seat.root, &seat.root.join(path)).await;
    if here.is_err() && path.ends_with(".rs") {
        return Ok(None);
    }
    let server = here.as_deref().ok();
    let view = view(f, svc, seat, files, path, server).await?;
    let at = (&rename.def, rename.name.as_deref());
    let def = definition(f, seat, &view, at, seen).await?;
    if def.name == rename.to {
        return Err(bad("the definition has this name"));
    }
    if def.names.contains(&rename.to) {
        return Err(bad(format!("{path} has a definition of `{}`", rename.to)));
    }
    let said = match server {
        Some(_) => {
            let what = ServerWhat::Rename(rename.to.clone());
            ask(f, seat, &view, path, (def.line, def.col), what).await?
        }
        None => ServerSaid::default(),
    };
    let mut hits = hits_of(seat, &view, &def.name, &said)?;
    let at_def = file_of(&view, seat, path).start_of(def.line as usize) + def.col as usize - 1;
    if server.is_some() && !hits.contains_key(&(path.to_owned(), at_def)) {
        return Err(bad(
            "the language server does not rename the definition itself",
        ));
    }
    let mut sites: Vec<Site> = said
        .places
        .iter()
        .filter_map(|p| {
            let rel = p.path.strip_prefix(&seat.root).ok()?.to_str()?;
            Some(Site::Proven {
                path: rel.to_owned(),
                line: p.line + 1,
                col: p.column + 1,
            })
        })
        .collect();
    sites.extend(open_places(f, seat, &view, path, &def, server, &said.places).await?);
    if server.is_none() {
        // the definition is the definition
        sites.retain(|s| {
            !matches!(s, Site::Ambiguous { path: p, line, col, .. }
                if p == path && *line == def.line && *col == def.col)
        });
        sites.push(Site::Proven {
            path: path.to_owned(),
            line: def.line,
            col: def.col,
        });
    }
    let Answered { at, others } = answered(
        &view.texts,
        &sites,
        &def.name,
        &rename.include,
        &rename.skip,
        &seat.checkout,
    )?;
    let mut changes = Vec::new();
    let mut done = Renamed {
        from: def.name.clone(),
        to: rename.to.clone(),
        files: BTreeMap::new(),
        shown: Vec::new(),
        others,
        by: server.map(str::to_owned),
    };
    let mut held = BTreeMap::new();
    for (rel, lines) in &at {
        let text = view.texts.get(rel).map(String::as_str).unwrap_or_default();
        let file = file_of(&view, seat, rel);
        let mut here = Vec::new();
        for (&line, cols) in lines {
            for &col in cols {
                let from = file.start_of(line as usize) + col as usize - 1;
                let hit = hits.remove(&(rel.clone(), from)).unwrap_or_else(|| Hit {
                    from,
                    to: from + def.name.len(),
                    new: rename.to.clone(),
                });
                here.push(hit);
            }
        }
        done.files.insert(rel.clone(), here.len());
        file.blocks(&here, &mut changes, &mut done.shown);
        held.insert(rel.clone(), text.to_owned());
    }
    let paths: Vec<String> = held.keys().cloned().collect();
    f.door(&seat.root, paths).await.map_err(bad)?;
    svc.overlay_proven(seat, held, changes).await?;
    Ok(Some(done))
}
