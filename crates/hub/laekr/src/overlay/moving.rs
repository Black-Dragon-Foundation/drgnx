//! `change move`: a top-level item of a Rust file goes to another file of its crate, with the imports that it needs,
//! and every use that the resolver proves names its new place (`hrafn::resolve`). A use that is not proven refuses the
//! call, as `change rename` does.

use hefill::handle::Checkout;
use std::collections::{BTreeMap, BTreeSet};

use hefill::apply::Change;
use hefill::ledger::Sent;
use hrafn::chunk::ParserSet;
use hrafn::resolve::{ResolveView, Site, can_move, def_at, move_item, uses_of};
use serde_json::Value;

use super::imports::change_of;
use super::rename::{Answered, answered, bad, def_arg, def_line, line_of};
use super::replace::{File, Place};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub def: Place,
    /// The name of the item that the handle of `def` holds.
    pub name: Option<String>,
    pub to: String,
    pub include: Vec<Place>,
    pub skip: Vec<Place>,
}

/// What a move did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Done {
    pub name: String,
    pub from: String,
    pub to: String,
    /// The files that change.
    pub files: BTreeSet<String>,
    pub notes: Vec<String>,
    pub others: String,
}

impl Done {
    pub fn text(&self) -> String {
        let mut out = format!(
            "`{}` moved from {} to {}; {} files in your overlay: {}\n",
            self.name,
            self.from,
            self.to,
            self.files.len(),
            self.files
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        );
        for note in &self.notes {
            out.push_str(note);
            out.push('\n');
        }
        out.push_str(&self.others);
        out.push_str(
            "The resolver reads no types: `tx check` with `paths`, then your type check, is the proof.\n",
        );
        out
    }
}

/// The arguments of `change move`: `def`, `to`, and `include` and `skip`.
pub fn from_args(args: &Value) -> villa::Result<Move> {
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
            "args: `def` is the place of the item (path:line@hash or its handle)",
        ));
    };
    let to = obj.get("to").and_then(Value::as_str).unwrap_or_default();
    if to.is_empty() {
        return Err(bad("args: `to` is the file that takes the item"));
    }
    let (def, name) = def_arg(def)?;
    Ok(Move {
        def,
        name,
        to: to.to_owned(),
        include: list("include")?,
        skip: list("skip")?,
    })
}

/// The changes that make MOVE over VIEW; SEEN is what the session was sent by its reads.
pub(super) fn plan(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    moving: &Move,
    seen: &[Sent],
    checkout: &Checkout,
    proven: Option<Vec<Site>>,
) -> villa::Result<(Vec<Change>, Done)> {
    let path = &moving.def.path;
    let Some(text) = view.text(path)? else {
        return Err(bad(format!("{path}: no such file")));
    };
    File::new(path, &text, checkout).definition(&moving.def.lines, seen)?;
    let (line, name, end) = def_line(b, set, &text, &moving.def, moving.name.as_deref(), checkout)?;
    let (def, _) = def_at(b, set, path, &text, line, name.as_deref(), end)?;
    // a move that cannot be made is refused for that, before any question about a use
    can_move(b, set, view, &def, &moving.to)?;

    // a language server's places are the proof where there is one
    let sites = match proven {
        Some(sites) => sites,
        None => uses_of(b, set, view, &def)?,
    };
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    for site in &sites {
        let (Site::Proven { path, .. } | Site::Ambiguous { path, .. }) = site;
        if !texts.contains_key(path)
            && let Some(t) = view.text(path)?
        {
            texts.insert(path.clone(), t);
        }
    }
    let Answered { at, others } = answered(
        &texts,
        &sites,
        &def.name,
        &moving.include,
        &moving.skip,
        checkout,
    )?;
    let spots = at
        .into_iter()
        .map(|(path, lines)| {
            let spots = lines
                .into_iter()
                .flat_map(|(line, cols)| cols.into_iter().map(move |col| (line, col)))
                .collect();
            (path, spots)
        })
        .collect();
    let moved = move_item(b, set, view, &def, line, &moving.to, &spots)?;

    let mut done = Done {
        name: def.name,
        from: path.clone(),
        to: moving.to.clone(),
        notes: moved.notes,
        others,
        ..Done::default()
    };
    let mut changes = Vec::new();
    for (path, after) in &moved.texts {
        let before = view.text(path)?.unwrap_or_default();
        if before != *after {
            done.files.insert(path.clone());
            changes.push(change_of(path, &before, after));
        }
    }
    Ok((changes, done))
}

#[cfg(test)]
mod tests;
