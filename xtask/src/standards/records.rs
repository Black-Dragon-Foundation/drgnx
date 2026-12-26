//! The `record-value` rule (docs/develop/standards/store.md, "Records"): a type that a `[[store]]` row lists in `records`
//! holds no `serde_json::Value` or `serde_json::Map`, in no field and in no type of the workspace that a field leads to.
//! An untyped value one level lower is found too.
//!
//! The types are read from the source, with no compiler: a name is looked up in its own file, then as its file's `use`
//! lines say, then in its own crate. Where two types of a crate have the name, both are followed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::Finding;
use super::stores::Store;

/// The rule's name.
pub const RULE: &str = "record-value";

/// A source file of the workspace: its path in the repository and its crate.
pub type Source = (String, String);

/// One file as the rule reads it.
struct File {
    krate: String,
    /// Each name a `use` line brings, with the first word of its path; `*` for a glob, one entry for each.
    imports: Vec<(String, String)>,
    /// Each struct, enum and type alias, by name.
    types: BTreeMap<String, Vec<Field>>,
}

/// One field of a type (an alias has one: what it names).
#[derive(Clone)]
struct Field {
    line: usize,
    name: String,
    ty: syn::Type,
}

/// The files of the workspace, parsed as they are asked for.
struct Workspace<'a> {
    files: &'a [Source],
    crates: BTreeSet<String>,
    read: &'a mut dyn FnMut(&str) -> Option<String>,
    texts: BTreeMap<String, String>,
    parsed: BTreeMap<String, File>,
}

impl Workspace<'_> {
    fn text(&mut self, rel: &str) -> &str {
        let read = &mut self.read;
        self.texts
            .entry(rel.to_string())
            .or_insert_with(|| read(rel).unwrap_or_default())
    }

    /// The file at REL; a file that does not parse holds nothing (the compiler says why).
    fn file(&mut self, rel: &str) -> &File {
        if !self.parsed.contains_key(rel) {
            let krate = self
                .files
                .iter()
                .find(|(f, _)| f == rel)
                .map(|(_, k)| k.clone())
                .unwrap_or_default();
            let mut file = File {
                krate,
                imports: Vec::new(),
                types: BTreeMap::new(),
            };
            if let Ok(syntax) = syn::parse_file(self.text(rel)) {
                Items(&mut file).visit_file(&syntax);
            }
            self.parsed.insert(rel.to_string(), file);
        }
        &self.parsed[rel]
    }

    /// The files of crate KRATE that define NAME.
    fn defining(&mut self, krate: &str, name: &str) -> Vec<String> {
        let krate = crate_ident(krate);
        let of: Vec<String> = self
            .files
            .iter()
            .filter(|(_, k)| crate_ident(k) == krate)
            .map(|(f, _)| f.clone())
            .collect();
        of.into_iter()
            .filter(|f| self.text(f).contains(name) && self.file(f).types.contains_key(name))
            .collect()
    }

    /// The files that define the type that PATH, written in the file REL, names; none for a type from outside the
    /// workspace.
    fn resolve(&mut self, rel: &str, path: &[String]) -> Vec<String> {
        let Some(name) = path.last() else {
            return Vec::new();
        };
        // the first word of the path says where to look: a qualifier, or the name itself when it is bare
        let Some(head) = path.first() else {
            return Vec::new();
        };
        let file = self.file(rel);
        let own = file.krate.clone();
        if path.len() == 1 && file.types.contains_key(name) {
            return vec![rel.to_string()];
        }
        let mut from: Vec<String> = file
            .imports
            .iter()
            .filter(|(n, _)| n == head)
            .map(|(_, first)| first.clone())
            .collect();
        let globs: Vec<String> = file
            .imports
            .iter()
            .filter(|(n, _)| n == "*")
            .map(|(_, first)| first.clone())
            .collect();
        let imported = !from.is_empty();
        if !imported {
            from.push(head.clone());
        }
        let mut out = Vec::new();
        for first in from {
            if matches!(first.as_str(), "crate" | "self" | "super") {
                out.extend(self.defining(&own, name));
            } else if self.crates.contains(&first) {
                out.extend(self.defining(&first, name));
            } else if !imported {
                // a module of this crate, a bare name from a glob, or nothing of ours
                let found = self.defining(&own, name);
                if found.is_empty() {
                    for glob in &globs {
                        if self.crates.contains(glob) {
                            out.extend(self.defining(glob, name));
                        }
                    }
                }
                out.extend(found);
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Whether PATH, written in the file REL, is `serde_json::Value` or `serde_json::Map`.
    fn untyped(&mut self, rel: &str, path: &[String]) -> bool {
        let (Some(head), Some(name)) = (path.first(), path.last()) else {
            return false;
        };
        if !matches!(name.as_str(), "Value" | "Map") {
            return false;
        }
        let file = self.file(rel);
        let json = head == "serde_json"
            || file
                .imports
                .iter()
                .any(|(n, first)| n == head && first == "serde_json");
        json && !(path.len() == 1 && file.types.contains_key(name))
    }
}

/// A package's name as a path writes it.
fn crate_ident(name: &str) -> String {
    name.replace('-', "_")
}

/// Collects a file's `use` lines and types, the types of its child modules too.
struct Items<'a>(&'a mut File);

impl Items<'_> {
    fn add(&mut self, name: &syn::Ident, fields: Vec<Field>) {
        self.0
            .types
            .entry(name.to_string())
            .or_default()
            .extend(fields);
    }

    fn uses(&mut self, tree: &syn::UseTree, first: Option<&str>, last: &str) {
        match tree {
            syn::UseTree::Path(p) => {
                let word = p.ident.to_string();
                self.uses(&p.tree, first.or(Some(&word)), &word);
            }
            syn::UseTree::Name(n) => {
                let name = n.ident.to_string();
                let name = if name == "self" { last.into() } else { name };
                let first = first.unwrap_or(&name).to_string();
                self.0.imports.push((name, first));
            }
            syn::UseTree::Rename(r) => {
                let first = first.map_or_else(|| r.ident.to_string(), str::to_string);
                self.0.imports.push((r.rename.to_string(), first));
            }
            syn::UseTree::Glob(_) => {
                if let Some(first) = first {
                    self.0.imports.push(("*".into(), first.into()));
                }
            }
            syn::UseTree::Group(g) => {
                for t in &g.items {
                    self.uses(t, first, last);
                }
            }
        }
    }
}

/// The fields of FIELDS that are stored, each under the name PREFIX gives it.
fn stored(fields: &syn::Fields, prefix: &str) -> Vec<Field> {
    fields
        .iter()
        .enumerate()
        .filter(|(_, f)| !skipped(&f.attrs))
        .map(|(i, f)| Field {
            line: f.ty.span().start().line,
            name: format!(
                "{prefix}{}",
                f.ident
                    .as_ref()
                    .map_or_else(|| i.to_string(), ToString::to_string)
            ),
            ty: f.ty.clone(),
        })
        .collect()
}

/// Whether ATTRS hold `#[serde(skip)]`: the field is not stored.
fn skipped(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("serde")
            && a.meta.require_list().is_ok_and(|l| {
                l.tokens
                    .to_string()
                    .split(',')
                    .any(|word| word.trim() == "skip")
            })
    })
}

impl<'ast> Visit<'ast> for Items<'_> {
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        self.uses(&u.tree, None, "");
    }

    fn visit_item_struct(&mut self, s: &'ast syn::ItemStruct) {
        self.add(&s.ident, stored(&s.fields, ""));
    }

    fn visit_item_enum(&mut self, e: &'ast syn::ItemEnum) {
        let fields = e
            .variants
            .iter()
            .filter(|v| !skipped(&v.attrs))
            .flat_map(|v| stored(&v.fields, &format!("{}.", v.ident)))
            .collect();
        self.add(&e.ident, fields);
    }

    fn visit_item_type(&mut self, t: &'ast syn::ItemType) {
        let field = Field {
            line: t.ty.span().start().line,
            name: "=".into(),
            ty: (*t.ty).clone(),
        };
        self.add(&t.ident, vec![field]);
    }

    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if !m.attrs.iter().any(|a| {
            a.path().is_ident("cfg")
                && a.meta
                    .require_list()
                    .is_ok_and(|l| l.tokens.to_string() == "test")
        }) {
            visit::visit_item_mod(self, m);
        }
    }
}

/// Every type path that TY names, its own and those of its arguments.
fn paths(ty: &syn::Type) -> Vec<Vec<String>> {
    struct Paths(Vec<Vec<String>>);
    impl<'ast> Visit<'ast> for Paths {
        fn visit_type_path(&mut self, t: &'ast syn::TypePath) {
            self.0.push(
                t.path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect(),
            );
            visit::visit_type_path(self, t);
        }
    }
    let mut out = Paths(Vec::new());
    out.visit_type(ty);
    out.0
}

fn finding(file: PathBuf, line: usize, message: String) -> Finding {
    Finding {
        file,
        line,
        id: "store".into(),
        rule: RULE.into(),
        message,
        krate: None,
    }
}

/// The findings of the types that STORES list, over FILES, each file's text read by READ.
pub fn check(
    stores: &[Store],
    files: &[Source],
    read: &mut dyn FnMut(&str) -> Option<String>,
) -> Vec<Finding> {
    let mut ws = Workspace {
        files,
        crates: files.iter().map(|(_, k)| crate_ident(k)).collect(),
        read,
        texts: BTreeMap::new(),
        parsed: BTreeMap::new(),
    };
    let mut out = Vec::new();
    // each type still to read: its file, its name, and the listed type with the fields that lead to it
    let mut todo: Vec<(String, String, String)> = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for s in stores {
        for name in &s.records {
            let found = ws.defining(&s.owner, name);
            if found.is_empty() {
                out.push(finding(
                    "standards.toml".into(),
                    1,
                    format!(
                        "store `{}`: its record `{name}` is no struct, enum or type of `{}`",
                        s.name, s.owner
                    ),
                ));
            }
            for file in found {
                todo.push((file, name.clone(), name.clone()));
            }
        }
    }
    while let Some((rel, name, chain)) = todo.pop() {
        if !seen.insert((rel.clone(), name.clone())) {
            continue;
        }
        let fields = ws.file(&rel).types.get(&name).cloned().unwrap_or_default();
        for field in fields {
            let at = format!("{chain}.{}", field.name);
            for path in paths(&field.ty) {
                let Some(last) = path.last().cloned() else {
                    continue;
                };
                if ws.untyped(&rel, &path) {
                    out.push(finding(
                        PathBuf::from(&rel),
                        field.line,
                        format!("`{at}` is a `serde_json::{last}` in a record: give it a type"),
                    ));
                    continue;
                }
                for file in ws.resolve(&rel, &path) {
                    todo.push((file, last.clone(), at.clone()));
                }
            }
        }
    }
    out.sort_by(|a, b| (&a.file, a.line, &a.message).cmp(&(&b.file, b.line, &b.message)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(records: &[&str]) -> Store {
        let list: Vec<String> = records.iter().map(|r| format!("\"{r}\"")).collect();
        toml::from_str(&format!(
            "name = \"s\"\nowner = \"own\"\nclass = \"source\"\nwriters = []\nversion = \"v\"\nrestart = \"r\"\n\
             records = [{}]",
            list.join(", ")
        ))
        .unwrap()
    }

    fn found(records: &[&str], files: &[(&str, &str, &str)]) -> Vec<String> {
        let sources: Vec<Source> = files
            .iter()
            .map(|(f, k, _)| (f.to_string(), k.to_string()))
            .collect();
        let mut read = |rel: &str| {
            files
                .iter()
                .find(|(f, ..)| *f == rel)
                .map(|(.., t)| t.to_string())
        };
        check(&[store(records)], &sources, &mut read)
            .into_iter()
            .map(|f| format!("{}:{} {}", f.file.display(), f.line, f.message))
            .collect()
    }

    const BAD: &str = "is a `serde_json::Value` in a record: give it a type";

    #[test]
    fn a_value_two_levels_down_is_found() {
        let out = found(
            &["Job"],
            &[
                (
                    "own/src/job.rs",
                    "own",
                    "use crate::place::Place;\nstruct Job { place: Option<Place> }",
                ),
                (
                    "own/src/place.rs",
                    "own",
                    "use other_crate::Pack;\npub struct Place { packs: Vec<(u32, Pack)> }",
                ),
                (
                    "other/src/lib.rs",
                    "other-crate",
                    "use serde_json::Value;\npub enum Pack { None, Set { words: Value } }",
                ),
            ],
        );
        assert_eq!(
            out,
            [format!(
                "other/src/lib.rs:2 `Job.place.packs.Set.words` {BAD}"
            )]
        );
    }

    #[test]
    fn a_full_path_a_map_and_an_alias_are_found() {
        let out = found(
            &["Job"],
            &[(
                "own/src/job.rs",
                "own",
                "use serde_json as json;\ntype Facts = json::Value;\nstruct Job {\n a: serde_json::Value,\n b: Facts,\n c: serde_json::Map<String, u32>,\n}",
            )],
        );
        assert_eq!(
            out,
            [
                format!("own/src/job.rs:2 `Job.b.=` {BAD}"),
                format!("own/src/job.rs:4 `Job.a` {BAD}"),
                "own/src/job.rs:6 `Job.c` is a `serde_json::Map` in a record: give it a type"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn a_type_of_ours_named_value_a_field_not_stored_and_an_unlisted_type_are_not() {
        let out = found(
            &["Job"],
            &[
                (
                    "own/src/job.rs",
                    "own",
                    "use std::path::PathBuf;\nenum Value { One }\nstruct Job { v: Value, p: PathBuf, #[serde(skip)] live: serde_json::Value }\nstruct Wire { raw: serde_json::Value }",
                ),
                (
                    "own/src/path.rs",
                    "own",
                    "struct PathBuf { raw: serde_json::Value }",
                ),
            ],
        );
        assert_eq!(out, Vec::<String>::new());
    }

    #[test]
    fn a_listed_name_that_is_nowhere_is_a_finding() {
        let out = found(&["Gone"], &[("own/src/job.rs", "own", "struct Job;")]);
        assert_eq!(
            out,
            ["standards.toml:1 store `s`: its record `Gone` is no struct, enum or type of `own`"]
        );
    }
}
