//! `change signature`: add, remove and move the parameters of a Rust function, in its definition and in every call that
//! the resolver proves (`hrafn::resolve`). A use that is not proven refuses the call, as `change rename` does, and so
//! does a use as a function value: the tool reads no types, so it cannot find the calls of that value.

use hefill::handle::Checkout;
use std::collections::{BTreeMap, BTreeSet};

use hefill::apply::{Change, Target};
use hefill::ledger::Sent;
use hrafn::chunk::ParserSet;
use hrafn::resolve::{
    AmbiguousWhy, ParamEdit, ResolveView, Site, Use, def_at, parse_faults, rewrite_call,
    rewrite_params, use_at, uses_of,
};
use serde_json::Value;

use super::imports::change_of;
use super::rename::{Answered, answered, bad, def_arg, def_line, line_of};
use super::replace::{File, Place, Shown, changed_lines};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub def: Place,
    /// The name of the function that the handle of `def` holds.
    pub name: Option<String>,
    pub edits: Vec<ParamEdit>,
    pub include: Vec<Place>,
    pub skip: Vec<Place>,
}

/// What a change of a signature did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signed {
    pub name: String,
    pub calls: usize,
    /// The files that change.
    pub files: BTreeSet<String>,
    pub shown: Vec<Shown>,
    pub others: String,
    /// The removed arguments that can do something: the file, the line and the text of each.
    pub gone: Vec<(String, u32, String)>,
}

impl Signed {
    pub fn text(&self) -> String {
        let mut out = format!(
            "`{}`: its parameters and {} calls, {} files in your overlay\n",
            self.name,
            self.calls,
            self.files.len()
        );
        changed_lines(&self.shown, &mut out);
        if !self.gone.is_empty() {
            let places: Vec<String> = self
                .gone
                .iter()
                .map(|(path, line, text)| format!("{path}:{line} `{text}`"))
                .collect();
            out.push_str(&format!(
                "Look at these: the removed argument does something, and that is gone now: {}\n",
                places.join(", ")
            ));
        }
        out.push_str(&self.others);
        out.push_str(
            "The resolver reads no types: `tx check` with `paths`, then your type check, is the proof.\n",
        );
        out
    }
}

fn edit_of(v: &Value) -> villa::Result<ParamEdit> {
    let form = || {
        bad(
            "args: each edit is {\"add\": {at, decl, value}}, {\"remove\": {at}} or {\"move\": {from, to}}",
        )
    };
    let entry = v.as_object().filter(|o| o.len() == 1).ok_or_else(form)?;
    let (kind, fields) = entry.iter().next().ok_or_else(form)?;
    let at = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .ok_or_else(form)
    };
    let text = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(form)
    };
    match kind.as_str() {
        "add" => Ok(ParamEdit::Add {
            at: at("at")?,
            decl: text("decl")?,
            value: text("value")?,
        }),
        "remove" => Ok(ParamEdit::Remove { at: at("at")? }),
        "move" => Ok(ParamEdit::Move {
            from: at("from")?,
            to: at("to")?,
        }),
        _ => Err(form()),
    }
}

/// The arguments of `change signature`: `def`, `edits`, and `include` and `skip`.
pub fn from_args(args: &Value) -> villa::Result<Signature> {
    let Some(obj) = args.as_object() else {
        return Err(bad("args: an object with `def` and `edits`"));
    };
    let known = ["def", "edits", "include", "skip"];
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
            "args: `def` is the place of the function (path:line@hash or its handle)",
        ));
    };
    let edits = obj
        .get("edits")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| bad("args: `edits` is a list of edits of the parameters"))?;
    let (def, name) = def_arg(def)?;
    Ok(Signature {
        def,
        name,
        edits: edits.iter().map(edit_of).collect::<villa::Result<_>>()?,
        include: list("include")?,
        skip: list("skip")?,
    })
}

/// The changes that make SIGNATURE over VIEW; SEEN is what the session was sent by its reads.
pub(super) fn plan(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    signature: &Signature,
    seen: &[Sent],
    checkout: &Checkout,
    proven: Option<Vec<Site>>,
) -> villa::Result<(Vec<Change>, Signed)> {
    let path = &signature.def.path;
    let Some(text) = view.text(path)? else {
        return Err(bad(format!("{path}: no such file")));
    };
    File::new(path, &text, checkout).definition(&signature.def.lines, seen)?;
    let (line, name, end) = def_line(
        b,
        set,
        &text,
        &signature.def,
        signature.name.as_deref(),
        checkout,
    )?;
    let (def, col) = def_at(b, set, path, &text, line, name.as_deref(), end)?;
    let (_, receiver) = rewrite_params(b, set, path, &text, (line, col), &signature.edits)?;

    let mut texts: BTreeMap<String, String> = BTreeMap::from([(path.clone(), text)]);
    let mut sites = Vec::new();
    // a language server's places are the proof where there is one
    let found = match proven {
        Some(sites) => sites,
        None => uses_of(b, set, view, &def)?,
    };
    for site in found {
        let at = match &site {
            Site::Proven { path, .. } | Site::Ambiguous { path, .. } => path,
        };
        if !texts.contains_key(at)
            && let Some(t) = view.text(at)?
        {
            texts.insert(at.clone(), t);
        }
        match site {
            Site::Proven { path, line, col } => {
                let held = texts.get(&path).map(String::as_str).unwrap_or_default();
                match use_at(b, set, &path, held, (line, col))? {
                    Use::Call => sites.push(Site::Proven { path, line, col }),
                    Use::Import => {}
                    Use::Value => sites.push(Site::Ambiguous {
                        path,
                        line,
                        col,
                        why: AmbiguousWhy::AsValue,
                    }),
                }
            }
            other => sites.push(other),
        }
    }
    let Answered { at, others } = answered(
        &texts,
        &sites,
        &def.name,
        &signature.include,
        &signature.skip,
        checkout,
    )?;

    let mut done = Signed {
        name: def.name.clone(),
        others,
        ..Signed::default()
    };
    let mut spots: BTreeMap<String, BTreeSet<(u32, u32)>> = BTreeMap::new();
    for (file, lines) in at {
        for (line, cols) in lines {
            done.calls += cols.len();
            spots
                .entry(file.clone())
                .or_default()
                .extend(cols.into_iter().map(|col| (line, col)));
        }
    }
    spots.entry(path.clone()).or_default().insert((line, col));

    let mut changes = Vec::new();
    for (file, spots) in &spots {
        let Some(before) = texts.get(file) else {
            return Err(bad(format!("{file}: no such file")));
        };
        let mut after = before.clone();
        // from the last to the first: an edit moves only what stands after the name it is at
        for &spot in spots.iter().rev() {
            after = if file == path && spot == (line, col) {
                rewrite_params(b, set, file, &after, spot, &signature.edits)?.0
            } else {
                let (after, gone) =
                    rewrite_call(b, set, file, &after, spot, &signature.edits, receiver)?;
                done.gone
                    .extend(gone.into_iter().map(|text| (file.clone(), spot.0, text)));
                after
            };
        }
        let errors = |text: &str| -> villa::Result<usize> {
            let faults = parse_faults(b, set, hrafn::files::Lang::RUST, text)
                .map_err(|e| bad(format!("{file}: {e}")))?;
            Ok(faults.map_or(0, |f| f.errors().len()))
        };
        if errors(&after)? > errors(before)? {
            return Err(bad(format!(
                "{file}: with these edits the file does not parse: look at `decl` and `value`"
            )));
        }
        if after == *before {
            continue;
        }
        let change = change_of(file, before, &after);
        done.shown.push(shown(file, before, &change));
        done.files.insert(file.clone());
        changes.push(change);
    }
    done.gone.sort();
    Ok((changes, done))
}

/// The lines of BEFORE that CHANGE replaces, and their new text.
pub(super) fn shown(path: &str, before: &str, change: &Change) -> Shown {
    let (start, count) = match change.at {
        Target::Range { start, end, .. } => (start, end + 1 - start),
        _ => (1, 0),
    };
    Shown {
        path: path.to_owned(),
        line: start,
        before: before
            .split_inclusive('\n')
            .skip(start.saturating_sub(1) as usize)
            .take(count as usize)
            .collect(),
        after: change.new.clone(),
    }
}

#[cfg(test)]
mod tests;
