//! `change signature` and `change move` in a file that is not Rust, with the language server's references as the proof.
//! The lists are the ones that the grammar names (`hrafn::chunk::parts`); a use that is no call and no import is left to
//! the agent. No server moves one definition into a file that the caller chooses, so a move writes nothing and gives
//! what it needs to be done with plain edits.

use std::collections::{BTreeMap, BTreeSet};

use hefill::ledger::Sent;
use hrafn::chunk::parts::{Looked, Part, Want, of_file};
use hrafn::resolve::{AmbiguousWhy, ParamEdit, Site, defs_in, parse_faults};

use super::super::imports::change_of;
use super::super::rename::{Answered, answered, bad};
use super::super::replace::{File, Place};
use super::super::signature::{Signature, Signed, shown};
use super::{Def, Prover, View, ask, definition, open_places, view};
use super::{Seat, Service};
use crate::host::{ServerPlace, ServerWhat};

/// What the two ops ask the server first: its id, the definition and every place that it gives for it.
struct Proven {
    server: String,
    view: View,
    def: Def,
    /// The places of the server, the definition's own left out: file, line and column from 1.
    uses: Vec<(String, u32, u32)>,
    /// The places with the name that the server does not speak of, or cannot be asked about.
    open: Vec<Site>,
}

async fn proven<P: Prover + ?Sized>(
    f: &P,
    svc: &Service,
    seat: &Seat,
    (place, held): (&Place, Option<&str>),
    files: &[String],
    seen: &[Sent],
) -> villa::Result<Proven> {
    let path = place.path.as_str();
    let server = match f.here(&seat.root, &seat.root.join(path)).await {
        Ok(server) => server,
        Err(why) if why.is_empty() => {
            return Err(bad(format!(
                "{path}: the places of this change come from a language server, and no installed language pack names \
                 one for this file"
            )));
        }
        Err(why) => {
            return Err(bad(format!(
                "{path}: the places of this change come from its language server, and {why}. Turn it on and call again"
            )));
        }
    };
    let view = view(f, svc, seat, files, path, Some(&server)).await?;
    let def = definition(f, seat, &view, (place, held), seen).await?;
    let at = (def.line, def.col);
    let said = ask(f, seat, &view, path, at, ServerWhat::References).await?;
    if said.places.is_empty() {
        return Err(bad("the language server knows no place of this definition"));
    }
    let target = seat.root.join(path);
    let own =
        |p: &ServerPlace| p.path == target && p.line == def.line - 1 && p.column == def.col - 1;
    let mut uses = Vec::new();
    for p in said.places.iter().filter(|p| !own(p)) {
        let rel = p
            .path
            .strip_prefix(&seat.root)
            .ok()
            .and_then(|r| r.to_str());
        let Some(rel) = rel.filter(|r| view.texts.contains_key(*r)) else {
            return Err(bad(
                "the language server names a use in a file that this session may not change",
            ));
        };
        uses.push((rel.to_owned(), p.line + 1, p.column + 1));
    }
    let mut covered = said.places;
    if !covered.iter().any(own) {
        covered.push(ServerPlace {
            path: target,
            line: def.line - 1,
            column: def.col - 1,
            end_line: def.line - 1,
            end_column: def.col,
            text: String::new(),
        });
    }
    let open = open_places(f, seat, &view, path, &def, Some(&server), &covered).await?;
    Ok(Proven {
        server,
        view,
        def,
        uses,
        open,
    })
}

/// What the grammar says at (LINE, COL) of TEXT, the file PATH.
async fn look<P: Prover + ?Sized>(
    f: &P,
    seat: &Seat,
    path: &str,
    text: &str,
    (line, col): (u32, u32),
    want: Want,
) -> villa::Result<Looked> {
    let at = File::new(path, text, &seat.checkout).start_of(line as usize) + col as usize - 1;
    let (set, path, text) = (f.parsers(), path.to_owned(), text.to_owned());
    crate::clock::blocking(move |b| {
        let lang = hrafn::files::classify(&path, text.as_bytes()).0;
        of_file(b, &set, (&path, lang), &text, at, want)
            .ok_or_else(|| bad(format!("{path}: its grammar does not read it now")))
    })
    .await?
}

/// The entries OLD of a list after EDITS, and the arguments that went. A call can leave out its last arguments, so an
/// edit past its end is refused only where it would move another one.
fn edited(
    old: &[&str],
    edits: &[ParamEdit],
    params: bool,
) -> villa::Result<(Vec<String>, Vec<String>)> {
    let mut list: Vec<String> = old.iter().map(|s| (*s).to_owned()).collect();
    let mut gone = Vec::new();
    for edit in edits {
        let len = list.len();
        let outside = |at: usize| bad(format!("there is no parameter {at}: a list has {len}"));
        match edit {
            ParamEdit::Add { at, decl, value } => {
                if *at > len {
                    return Err(outside(*at));
                }
                list.insert(*at, if params { decl } else { value }.clone());
            }
            ParamEdit::Remove { at } => {
                if *at < len {
                    gone.push(list.remove(*at));
                } else if params {
                    return Err(outside(*at));
                }
            }
            ParamEdit::Move { from, to } => {
                if *from < len && *to < len {
                    let entry = list.remove(*from);
                    list.insert(*to, entry);
                } else if params || *from < len || *to < len {
                    return Err(outside(*from.max(to)));
                }
            }
        }
    }
    Ok((list, gone))
}

/// TEXT with the list PART holding NEW: a list over several lines keeps its lines.
fn relisted(text: &str, part: &Part, new: &[String]) -> String {
    let list = &text[part.start..part.end];
    let written = match (part.items.first(), part.items.last()) {
        _ if new.is_empty() => "()".to_owned(),
        (Some(&(first, _)), Some(&(_, last))) => {
            let head = &text[part.start..first];
            let between = if list.contains('\n') {
                let indent = head.rsplit('\n').next().unwrap_or_default();
                format!(",\n{indent}")
            } else {
                ", ".to_owned()
            };
            format!("{head}{}{}", new.join(&between), &text[last..part.end])
        }
        _ => format!("({})", new.join(", ")),
    };
    format!("{}{written}{}", &text[..part.start], &text[part.end..])
}

/// `change signature` of a definition that is not Rust.
pub(in super::super) async fn signature<P: Prover + ?Sized>(
    f: &P,
    svc: &Service,
    seat: &Seat,
    signature: &Signature,
    files: &[String],
    seen: &[Sent],
) -> villa::Result<Signed> {
    let at = (&signature.def, signature.name.as_deref());
    let proof = proven(f, svc, seat, at, files, seen).await?;
    let Proven {
        server,
        view,
        def,
        uses,
        open,
    } = proof;
    let path = signature.def.path.as_str();
    let text = view.texts.get(path).cloned().unwrap_or_default();
    let looked = look(f, seat, path, &text, (def.line, def.col), Want::Params).await?;
    let Some(params) = looked.part else {
        let why = if looked.named {
            format!(
                "{path}:{}: the grammar gives no parameter list here",
                def.line
            )
        } else {
            format!(
                "{path}: its grammar names no parameter list: change it by hand, then `tx check`"
            )
        };
        return Err(bad(why));
    };
    if let Some(why) = &params.unfit {
        return Err(bad(format!(
            "{path}:{}: {why}: change it by hand",
            def.line
        )));
    }

    let mut sites = open;
    for (rel, line, col) in uses {
        let held = view.texts.get(&rel).cloned().unwrap_or_default();
        let looked = look(f, seat, &rel, &held, (line, col), Want::Args).await?;
        match looked.part {
            Some(_) => sites.push(Site::Proven {
                path: rel,
                line,
                col,
            }),
            None if looked.import => {}
            None => sites.push(Site::Ambiguous {
                path: rel,
                line,
                col,
                why: AmbiguousWhy::AsValue,
            }),
        }
    }
    let Answered { at, others } = answered(
        &view.texts,
        &sites,
        &def.name,
        &signature.include,
        &signature.skip,
        &seat.checkout,
    )?;

    let mut done = Signed {
        name: def.name.clone(),
        others: others + &format!("The uses are those of the language server {server}.\n"),
        ..Signed::default()
    };
    let mut spots: BTreeMap<String, BTreeSet<(u32, u32)>> = BTreeMap::new();
    for (file, lines) in at {
        for (line, cols) in lines {
            done.calls += cols.len();
            let of = spots.entry(file.clone()).or_default();
            of.extend(cols.into_iter().map(|col| (line, col)));
        }
    }
    spots
        .entry(path.to_owned())
        .or_default()
        .insert((def.line, def.col));

    let mut changes = Vec::new();
    let mut held = BTreeMap::new();
    for (file, spots) in &spots {
        let Some(before) = view.texts.get(file) else {
            return Err(bad(format!("{file}: no such file")));
        };
        let mut after = before.clone();
        // from the last to the first: an edit moves only what stands after the name it is at
        for &(line, col) in spots.iter().rev() {
            let own = file == path && (line, col) == (def.line, def.col);
            let want = if own { Want::Params } else { Want::Args };
            let part = look(f, seat, file, &after, (line, col), want).await?.part;
            let Some(part) = part else {
                return Err(bad(format!(
                    "{file}:{line}: no argument list is there: change it by hand and put it in `skip`"
                )));
            };
            if let Some(why) = &part.unfit {
                return Err(bad(format!("{file}:{line}: {why}: change it by hand")));
            }
            // a method called on a value can get its first parameter from that value and not from an argument
            if !own && params.member && part.member && part.items.len() < params.items.len() {
                return Err(bad(format!(
                    "{file}:{line}: the call gives fewer arguments than the method has parameters, so its first \
                     parameter may be the value that it is called on: change this signature by hand"
                )));
            }
            let old: Vec<&str> = part.items.iter().map(|&(a, z)| &after[a..z]).collect();
            let (new, gone) = edited(&old, &signature.edits, own)?;
            if !own {
                let does = gone.into_iter().filter(|g| g.contains('('));
                done.gone.extend(does.map(|g| (file.clone(), line, g)));
            }
            after = relisted(&after, &part, &new);
        }
        if after == *before {
            continue;
        }
        let (set, name, old, new) = (f.parsers(), file.clone(), before.clone(), after.clone());
        let worse = crate::clock::blocking(move |b| -> villa::Result<bool> {
            let lang = hrafn::files::classify(&name, old.as_bytes()).0;
            let errors = |text: &str| -> villa::Result<usize> {
                let faults =
                    parse_faults(b, &set, lang, text).map_err(|e| bad(format!("{name}: {e}")))?;
                Ok(faults.map_or(0, |f| f.errors().len()))
            };
            Ok(errors(&new)? > errors(&old)?)
        })
        .await??;
        if worse {
            return Err(bad(format!(
                "{file}: with these edits the file does not parse: look at `decl` and `value`"
            )));
        }
        let change = change_of(file, before, &after);
        done.shown.push(shown(file, before, &change));
        done.files.insert(file.clone());
        changes.push(change);
        held.insert(file.clone(), before.clone());
    }
    done.gone.sort();
    let paths: Vec<String> = held.keys().cloned().collect();
    f.door(&seat.root, paths).await.map_err(bad)?;
    svc.overlay_proven(seat, held, changes).await?;
    Ok(done)
}

/// `change move` of a definition that is not Rust: nothing is written, and the answer holds what a move by hand needs.
pub(in super::super) async fn move_by_hand<P: Prover + ?Sized>(
    f: &P,
    svc: &Service,
    seat: &Seat,
    at: (&Place, Option<&str>),
    to: &str,
    files: &[String],
    seen: &[Sent],
) -> villa::Result<String> {
    let proof = proven(f, svc, seat, at, files, seen).await?;
    let Proven {
        server,
        view,
        def,
        uses,
        open,
    } = proof;
    let path = at.0.path.clone();
    let text = view.texts.get(&path).cloned().unwrap_or_default();
    let (set, of, held, line, name) = (
        f.parsers(),
        path.clone(),
        text.clone(),
        def.line,
        def.name.clone(),
    );
    let found = crate::clock::blocking(move |b| defs_in(b, &set, &of, &held, line, line)).await??;
    let (start, end) = found
        .iter()
        .find(|d| d.name == name)
        .map_or((def.line, def.line), |d| (d.start, d.end));
    let body: Vec<&str> = text
        .lines()
        .skip(start.saturating_sub(1) as usize)
        .take((end + 1 - start) as usize)
        .collect();
    let mut out = format!(
        "Nothing is written: no language server moves one definition into a file that the caller chooses. Move `{}` \
         into {to} with plain edits, then `tx check`.\nIts definition, {path}:{start}-{end}:\n{}\nThe places that name \
         it, by the language server {server} (imports are among them):\n",
        def.name,
        body.join("\n")
    );
    let said = |rel: &str, line: u32| {
        let text = view.texts.get(rel);
        let text = text.and_then(|t| t.lines().nth(line.saturating_sub(1) as usize));
        format!("{rel}:{line}: {}\n", text.unwrap_or_default().trim())
    };
    for (rel, line, _) in &uses {
        out.push_str(&said(rel, *line));
    }
    let unsure: BTreeSet<(&str, u32)> = open
        .iter()
        .filter_map(|s| match s {
            Site::Ambiguous { path, line, .. } => Some((path.as_str(), *line)),
            Site::Proven { .. } => None,
        })
        .collect();
    if !unsure.is_empty() {
        out.push_str("Places with the name that the server does not prove, to look at:\n");
        for (rel, line) in unsure {
            out.push_str(&said(rel, line));
        }
    }
    Ok(out)
}
