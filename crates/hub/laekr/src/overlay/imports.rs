//! `change imports`: add, remove and prune the `use` declarations of Rust files of the overlay (`hrafn::resolve` reads
//! and writes them). One call is one edit: an import to remove that is not there changes nothing at all.

use std::collections::{BTreeMap, BTreeSet};

use hefill::apply::{Change, Target};
use hrafn::chunk::ParserSet;
use hrafn::resolve::{ResolveView, add_use, remove_use, unused_uses};
use serde_json::Value;

/// One import of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub path: String,
    pub item: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Imports {
    pub add: Vec<Item>,
    pub remove: Vec<Item>,
    /// Remove the unused imports of the files that the overlay has changed.
    pub prune: bool,
}

impl Imports {
    /// The files that the call names.
    pub(super) fn named(&self) -> BTreeSet<String> {
        self.add
            .iter()
            .chain(&self.remove)
            .map(|i| i.path.clone())
            .collect()
    }
}

/// What the call did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Imported {
    /// What was done in each changed file.
    pub files: BTreeMap<String, Vec<String>>,
    /// The imports that nothing names and that were kept: each may be a trait.
    pub kept: Vec<String>,
    /// The files whose imports no language server changed, each with why.
    pub unpruned: Vec<String>,
}

impl Imported {
    pub fn text(&self) -> String {
        let count: usize = self.files.values().map(Vec::len).sum();
        let mut out = match count {
            0 => "no import changed".to_owned(),
            _ => format!(
                "{} files, {count} changes in your overlay",
                self.files.len()
            ),
        };
        for (path, done) in &self.files {
            out.push_str(&format!("\n{path}: {}", done.join("; ")));
        }
        if !self.kept.is_empty() {
            out.push_str(&format!(
                "\nnot proven unused, so kept (a trait is used through its methods; name it in `remove` if it is none): {}",
                self.kept.join(", ")
            ));
        }
        for why in &self.unpruned {
            out.push_str(&format!("\nimports not pruned: {why}"));
        }
        out
    }
}

fn bad(why: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(format!("{why}. Nothing is changed"))
}

/// The arguments of `change imports`: `add` and `remove` (lists of `{path, item}`) and `prune`.
pub fn from_args(args: &Value) -> villa::Result<Imports> {
    let Some(args) = args.as_object() else {
        return Err(bad("`args` is an object"));
    };
    if let Some(k) = args
        .keys()
        .find(|k| !["add", "remove", "prune"].contains(&k.as_str()))
    {
        return Err(bad(format!("unknown key `{k}`")));
    }
    let list = |key: &str| -> villa::Result<Vec<Item>> {
        let entries = match args.get(key) {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(v) => v
                .as_array()
                .ok_or_else(|| bad(format!("`{key}` is a list of {{path, item}}")))?,
        };
        entries
            .iter()
            .map(|e| {
                let field = |name: &str| {
                    e.get(name)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                };
                match (field("path"), field("item")) {
                    (Some(path), Some(item)) => Ok(Item { path, item }),
                    _ => Err(bad(format!("`{key}`: each entry has `path` and `item`"))),
                }
            })
            .collect()
    };
    let imports = Imports {
        add: list("add")?,
        remove: list("remove")?,
        prune: args.get("prune").and_then(Value::as_bool).unwrap_or(false),
    };
    if imports.add.is_empty() && imports.remove.is_empty() && !imports.prune {
        return Err(bad("give `add`, `remove` or `prune`"));
    }
    Ok(imports)
}

/// The one change of lines that makes BEFORE into AFTER.
pub(super) fn change_of(path: &str, before: &str, after: &str) -> Change {
    let old: Vec<&str> = before.split_inclusive('\n').collect();
    let new: Vec<&str> = after.split_inclusive('\n').collect();
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let path = path.to_owned();
    let at = match old.len() - tail == head {
        true => Target::Insert {
            path,
            after: head as u32,
        },
        false => Target::Range {
            path,
            start: head as u32 + 1,
            end: (old.len() - tail) as u32,
        },
    };
    Change {
        at,
        new: new[head..new.len() - tail].concat(),
    }
}

/// The changes that make IMPORTS over the files of VIEW. PRUNED are the files whose unused imports go.
pub(super) fn plan(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    imports: &Imports,
    pruned: &BTreeSet<String>,
) -> villa::Result<(Vec<Change>, Imported)> {
    let mut done = Imported::default();
    let mut before: BTreeMap<String, String> = BTreeMap::new();
    let paths: BTreeSet<String> = imports.named().union(pruned).cloned().collect();
    for path in &paths {
        let Some(text) = view.text(path)? else {
            return Err(bad(format!("{path}: no such file")));
        };
        before.insert(path.clone(), text);
    }
    let mut after = before.clone();
    for Item { path, item } in &imports.remove {
        let text = after.entry(path.clone()).or_default();
        let Some(new) = remove_use(b, set, path, text, item)? else {
            return Err(bad(format!("{path}: no `use` brings `{item}`")));
        };
        *text = new;
        done.files
            .entry(path.clone())
            .or_default()
            .push(format!("removed {item}"));
    }
    for Item { path, item } in &imports.add {
        let text = after.entry(path.clone()).or_default();
        if let Some(new) = add_use(b, set, path, text, item)? {
            *text = new;
            done.files
                .entry(path.clone())
                .or_default()
                .push(format!("added {item}"));
        }
    }
    for path in pruned {
        let text = after.entry(path.clone()).or_default();
        // one at a time: each removal moves the declarations after it
        loop {
            let unused = unused_uses(b, set, view, path, text)?;
            let Some(one) = unused.iter().find(|u| u.proven) else {
                done.kept.extend(
                    unused
                        .iter()
                        .map(|u| format!("{path}:{} `{}`", u.line, u.name)),
                );
                break;
            };
            let item = format!("{} as {}", one.item, one.name);
            let Some(new) = remove_use(b, set, path, text, &item)? else {
                return Err(villa::Error::internal(format!(
                    "{path}: the unused import `{item}` cannot be removed"
                )));
            };
            *text = new;
            done.files
                .entry(path.clone())
                .or_default()
                .push(format!("removed {} (unused)", one.item));
        }
    }
    let changes = after
        .iter()
        .filter_map(|(path, new)| {
            let old = before.get(path)?;
            (old != new).then(|| change_of(path, old, new))
        })
        .collect();
    Ok((changes, done))
}

#[cfg(test)]
mod tests;
