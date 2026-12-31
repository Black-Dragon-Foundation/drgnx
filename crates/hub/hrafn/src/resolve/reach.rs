//! Which paths, as a file writes them, reach the definition: from the root of its own crate, through the crate's name
//! (`Cargo.toml`) from another one, and through the `pub use`s that give the definition another path.

use toml_edit::{DocumentMut, Item};

use super::{Parsed, ResolveView, contains_word, crate_root, imports, module_of, names};
use crate::chunk::ParserSet;

/// The paths of one file that reach the definition.
pub(super) struct Reach<'a> {
    /// The module of the file.
    pub module: &'a [String],
    /// Whether `crate::` there is the definition's crate.
    pub same_crate: bool,
    /// The name of the definition's crate as the file can write it.
    pub ext: Option<&'a str>,
}

impl Reach<'_> {
    /// Whether PATH, as written in the file, names one of TARGETS (paths from the definition's crate root).
    pub(super) fn hits(&self, path: &[String], targets: &[Vec<String>]) -> bool {
        if self.same_crate && targets.iter().any(|t| names(self.module, path, t)) {
            return true;
        }
        let Some(ext) = self.ext else {
            return false;
        };
        if path.first().map(String::as_str) != Some(ext) {
            return false;
        }
        let mut full = vec!["crate".to_owned()];
        full.extend_from_slice(&path[1..]);
        targets.contains(&full)
    }
}

/// The paths of the item ITEM, defined in the file DEF, from its crate's root: its own, and one for each `pub use` of it
/// (also of a `pub use`) under the same name. A glob gives none: another item can hide what it brings.
pub(super) fn paths_of(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    files: &[String],
    def: &str,
    item: &str,
) -> villa::Result<Vec<Vec<String>>> {
    // the public imports of the item's name in its crate: the module of each, and the path it imports
    let mut exports: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    for path in files {
        if crate_root(path) != crate_root(def) || !path.ends_with(".rs") {
            continue;
        }
        let Some(text) = view.text(path)? else {
            continue;
        };
        if !(contains_word(&text, item) && contains_word(&text, "pub")) {
            continue;
        }
        let Some(parsed) = Parsed::of(b, set, path, &text)? else {
            continue;
        };
        exports.extend(
            imports(&parsed)
                .into_iter()
                .filter(|i| i.public && !i.glob && i.local == item)
                .map(|i| (module_of(path), i.path)),
        );
    }
    let mut own = module_of(def);
    own.push(item.to_owned());
    let mut out = vec![own];
    loop {
        let before = out.len();
        for (module, path) in &exports {
            let mut there = module.clone();
            there.push(item.to_owned());
            if !out.contains(&there) && out.iter().any(|t| names(module, path, t)) {
                out.push(there);
            }
        }
        if out.len() == before {
            return Ok(out);
        }
    }
}

/// The definition's package, as other packages can name it.
pub(super) struct Package {
    dir: String,
    name: String,
    /// The name its library has in code.
    lib: String,
}

/// FILE in the folder DIR of the view.
fn under(dir: &str, file: &str) -> String {
    if dir.is_empty() {
        file.to_owned()
    } else {
        format!("{dir}/{file}")
    }
}

/// The folder that holds DIR; none for the root.
fn above(dir: &str) -> Option<&str> {
    (!dir.is_empty()).then(|| dir.rfind('/').map_or("", |at| &dir[..at]))
}

/// The nearest manifest at or above DIR that has the table TABLE, with its folder.
fn manifest(
    view: &impl ResolveView,
    dir: &str,
    table: &str,
) -> villa::Result<Option<(String, DocumentMut)>> {
    let mut at = Some(dir);
    while let Some(dir) = at {
        if let Some(text) = view.text(&under(dir, "Cargo.toml"))?
            && let Ok(doc) = text.parse::<DocumentMut>()
            && doc.get(table).is_some()
        {
            return Ok(Some((dir.to_owned(), doc)));
        }
        at = above(dir);
    }
    Ok(None)
}

/// The string at KEY of the table ITEM.
fn string<'a>(item: &'a Item, key: &str) -> Option<&'a str> {
    item.as_table_like()?.get(key)?.as_str()
}

/// The dependencies of the manifest DOC, of every kind and target: each key and what it says.
fn dependencies(doc: &DocumentMut) -> Vec<(&str, &Item)> {
    const KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let mut tables: Vec<&Item> = KINDS.iter().filter_map(|k| doc.get(k)).collect();
    if let Some(targets) = doc.get("target").and_then(Item::as_table_like) {
        for (_, target) in targets.iter() {
            if let Some(target) = target.as_table_like() {
                tables.extend(KINDS.iter().filter_map(|k| target.get(k)));
            }
        }
    }
    tables
        .into_iter()
        .filter_map(Item::as_table_like)
        .flat_map(|t| t.iter())
        .collect()
}

impl Package {
    /// The package that holds the file PATH; none when no manifest of the view does.
    pub(super) fn of(view: &impl ResolveView, path: &str) -> villa::Result<Option<Package>> {
        let Some((dir, doc)) = manifest(view, above(path).unwrap_or(""), "package")? else {
            return Ok(None);
        };
        let Some(name) = doc.get("package").and_then(|p| string(p, "name")) else {
            return Ok(None);
        };
        let lib = doc
            .get("lib")
            .and_then(|l| string(l, "name"))
            .unwrap_or(name)
            .replace('-', "_");
        let name = name.to_owned();
        Ok(Some(Package { dir, name, lib }))
    }

    /// The name by which the file PATH can write this package's library: none when its package does not depend on it,
    /// renames it, or gives its name to another package.
    pub(super) fn name_in(
        &self,
        view: &impl ResolveView,
        path: &str,
    ) -> villa::Result<Option<&str>> {
        let Some((dir, doc)) = manifest(view, above(path).unwrap_or(""), "package")? else {
            return Ok(None);
        };
        if dir == self.dir {
            return Ok(Some(&self.lib));
        }
        let workspace = manifest(view, &dir, "workspace")?.map(|(_, d)| d);
        let shared = workspace
            .as_ref()
            .and_then(|w| w.get("workspace"))
            .and_then(Item::as_table_like)
            .and_then(|w| w.get("dependencies"))
            .and_then(Item::as_table_like);
        let mut depends = false;
        for (key, entry) in dependencies(&doc) {
            let from_workspace = entry
                .as_table_like()
                .and_then(|t| t.get("workspace"))
                .and_then(Item::as_bool)
                == Some(true);
            let entry = match shared.and_then(|s| s.get(key)) {
                Some(shared) if from_workspace => shared,
                _ => entry,
            };
            let package = string(entry, "package").unwrap_or(key);
            if package == self.name {
                if package != key {
                    return Ok(None);
                }
                depends = true;
            } else if key.replace('-', "_") == self.lib {
                return Ok(None);
            }
        }
        Ok(depends.then_some(self.lib.as_str()))
    }
}
