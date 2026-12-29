//! The `host-port` rule (`docs/develop/hub.md`, "Crates of the hub"): each trait of our crates that the `[ports]` files
//! implement (the hub's connections to the crates below it) is in a `host.rs`, a `Host` extends the base or another
//! `Host`, no method of the base is declared again, and no return type holds a tuple or a guard.
//!
//! Limits: a type alias is read in the trait's own file only, so an alias of another file can hide a tuple or a guard.
//! A trait that comes in through a glob `use` is not seen, and neither is an impl outside the `[ports]` files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::Deserialize;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::Finding;

/// The rule's name.
const RULE: &str = "host-port";

/// The base traits: of a part of the hub's process (`Base`), and of a part that can also run in a service (`Reader`).
const BASES: [&str; 2] = ["Base", "Reader"];

/// `[ports]`: the files whose trait impls are the connections, and the file of the base traits, [`BASES`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ports {
    #[serde(default)]
    pub impls: Vec<String>,
    #[serde(default)]
    pub base: String,
}

/// The findings of the connections. SRC gives the source folder of a crate of ours; READ gives a file's text.
pub fn check(
    ports: &Ports,
    src: &dyn Fn(&str) -> Option<String>,
    read: &mut dyn FnMut(&str) -> Option<String>,
) -> Vec<Finding> {
    let mut out = Vec::new();
    if ports.impls.is_empty() {
        return out;
    }
    let base_methods: BTreeSet<String> = parse(&ports.base, read, &mut out)
        .iter()
        .flat_map(|f| &f.items)
        .filter_map(|i| match i {
            syn::Item::Trait(t) if is_base(&t.ident) => Some(methods(t)),
            _ => None,
        })
        .flatten()
        .map(|m| m.sig.ident.to_string())
        .collect();
    let mut seen = BTreeSet::new();
    for impls in &ports.impls {
        let Some(file) = parse(impls, read, &mut out) else {
            continue;
        };
        let mut uses = BTreeMap::new();
        for item in &file.items {
            if let syn::Item::Use(u) = item {
                imported(&u.tree, &mut Vec::new(), &mut uses);
            }
        }
        for item in &file.items {
            let syn::Item::Impl(syn::ItemImpl {
                trait_: Some((_, path, _)),
                ..
            }) = item
            else {
                continue;
            };
            let mut segments: Vec<String> =
                path.segments.iter().map(|s| s.ident.to_string()).collect();
            if let Some(full) = uses.get(&segments[0]) {
                segments.splice(..1, full.iter().cloned());
            }
            // a trait of std or of another workspace's crate is not a connection
            let Some((name, module)) = segments.split_last() else {
                continue;
            };
            let Some((krate, module)) = module.split_first() else {
                continue;
            };
            let dir = match krate.as_str() {
                "crate" => impls.split_once("/src/").map(|(c, _)| format!("{c}/src")),
                other => src(other),
            };
            let Some(dir) = dir else {
                continue;
            };
            let stem = if module.is_empty() {
                format!("{dir}/lib")
            } else {
                format!("{dir}/{}", module.join("/"))
            };
            let mut at = format!("{stem}.rs");
            if read(&at).is_none() {
                at = format!("{stem}/mod.rs");
            }
            if seen.insert((at.clone(), name.clone())) {
                one_trait(ports, &at, name, &base_methods, read, &mut out);
            }
        }
    }
    out
}

/// The findings of the trait NAME of the file AT.
fn one_trait(
    ports: &Ports,
    at: &str,
    name: &str,
    base_methods: &BTreeSet<String>,
    read: &mut dyn FnMut(&str) -> Option<String>,
    out: &mut Vec<Finding>,
) {
    let Some(file) = parse(at, read, out) else {
        return;
    };
    let mut aliases = BTreeMap::new();
    let mut found = None;
    for item in &file.items {
        match item {
            syn::Item::Type(t) => {
                aliases.insert(t.ident.to_string(), &*t.ty);
            }
            syn::Item::Trait(t) if t.ident == name => found = Some(t),
            _ => {}
        }
    }
    let Some(t) = found else {
        out.push(finding(at, 1, format!("the trait `{name}` is not in it")));
        return;
    };
    let line = |s: proc_macro2::Span| s.start().line;
    let head = line(t.ident.span());
    if !at.ends_with("/host.rs") {
        out.push(finding(at, head, format!("`{name}` is not in a host.rs")));
    }
    let base = at == ports.base && BASES.contains(&name);
    let extends = t.supertraits.iter().any(|s| match s {
        syn::TypeParamBound::Trait(b) => b
            .path
            .segments
            .last()
            .is_some_and(|s| is_base(&s.ident) || s.ident == "Host"),
        _ => false,
    });
    if name == "Host" && !extends {
        let message = "a `Host` that does not extend a base (`Base`, `Reader`) or another `Host`";
        out.push(finding(at, head, message.into()));
    }
    for m in methods(t) {
        let method = m.sig.ident.to_string();
        let at_line = line(m.sig.ident.span());
        if !base && base_methods.contains(&method) {
            let message = format!("`{method}` is a method of the base: do not declare it again");
            out.push(finding(at, at_line, message));
        }
        let syn::ReturnType::Type(_, ty) = &m.sig.output else {
            continue;
        };
        let mut v = Returned {
            aliases: &aliases,
            seen: BTreeSet::new(),
            tuple: false,
            guard: false,
        };
        v.visit_type(ty);
        for (hit, what) in [(v.tuple, "a tuple"), (v.guard, "a guard")] {
            if hit {
                let message = format!("`{method}` returns {what}");
                out.push(finding(at, m.sig.span().start().line, message));
            }
        }
    }
}

fn is_base(name: &syn::Ident) -> bool {
    BASES.iter().any(|b| name == b)
}

/// What a return type holds, through the type aliases of its file.
struct Returned<'a> {
    aliases: &'a BTreeMap<String, &'a syn::Type>,
    seen: BTreeSet<String>,
    tuple: bool,
    guard: bool,
}

impl<'ast> Visit<'ast> for Returned<'_> {
    fn visit_type_tuple(&mut self, t: &'ast syn::TypeTuple) {
        self.tuple |= !t.elems.is_empty();
        visit::visit_type_tuple(self, t);
    }

    fn visit_path_segment(&mut self, s: &'ast syn::PathSegment) {
        let name = s.ident.to_string();
        self.guard |= name.ends_with("Guard") || name == "Ref" || name == "RefMut";
        if let Some(&ty) = self.aliases.get(&name)
            && self.seen.insert(name)
        {
            self.visit_type(ty);
        }
        visit::visit_path_segment(self, s);
    }
}

fn methods(t: &syn::ItemTrait) -> impl Iterator<Item = &syn::TraitItemFn> {
    t.items.iter().filter_map(|i| match i {
        syn::TraitItem::Fn(f) => Some(f),
        _ => None,
    })
}

/// Each name a `use` tree brings in, with its full path.
fn imported(tree: &syn::UseTree, at: &mut Vec<String>, out: &mut BTreeMap<String, Vec<String>>) {
    match tree {
        syn::UseTree::Path(p) => {
            at.push(p.ident.to_string());
            imported(&p.tree, at, out);
            at.pop();
        }
        syn::UseTree::Name(n) => {
            let mut full = at.clone();
            full.push(n.ident.to_string());
            out.insert(n.ident.to_string(), full);
        }
        syn::UseTree::Rename(r) => {
            let mut full = at.clone();
            full.push(r.ident.to_string());
            out.insert(r.rename.to_string(), full);
        }
        syn::UseTree::Group(g) => g.items.iter().for_each(|t| imported(t, at, out)),
        syn::UseTree::Glob(_) => {}
    }
}

fn parse(
    at: &str,
    read: &mut dyn FnMut(&str) -> Option<String>,
    out: &mut Vec<Finding>,
) -> Option<syn::File> {
    let file = read(at).and_then(|t| syn::parse_file(&t).ok());
    if file.is_none() {
        out.push(finding(at, 1, "it cannot be read or parsed".into()));
    }
    file
}

fn finding(at: &str, line: usize, message: String) -> Finding {
    Finding {
        file: PathBuf::from(at),
        line,
        id: "standards".into(),
        rule: RULE.into(),
        message,
        krate: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Ports, check};
    use std::collections::BTreeMap;

    const BASE: &str = "pub trait Reader { fn bus(&self) -> u8; } \
                        pub trait Base: Reader { fn settings(&self) -> u8; }";

    /// The findings of a hub that implements trait `Host` of crate `a`, whose file PATH holds TRAITS.
    fn found_at(path: &str, traits: &str) -> Vec<String> {
        let module = if path == "a/src/host.rs" {
            "host"
        } else {
            "other"
        };
        let files = BTreeMap::from([
            ("b/src/host.rs", BASE.to_string()),
            (path, traits.to_string()),
            (
                "hub/src/hosts.rs",
                format!(
                    "use a::{module}::Host; impl Host for Front {{}} impl Drop for Front {{}} \
                     impl std::fmt::Debug for Front {{}}"
                ),
            ),
        ]);
        let ports = Ports {
            impls: vec!["hub/src/hosts.rs".into()],
            base: "b/src/host.rs".into(),
        };
        let src = |name: &str| ["a", "b"].contains(&name).then(|| format!("{name}/src"));
        check(&ports, &src, &mut |f| files.get(f).cloned())
            .into_iter()
            .map(|f| f.message)
            .collect()
    }

    fn found(traits: &str) -> Vec<String> {
        found_at("a/src/host.rs", traits)
    }

    fn one(found: &[String], words: &str) {
        assert!(
            found.len() == 1 && found[0].contains(words),
            "{words}: {found:?}"
        );
    }

    #[test]
    fn a_host_that_keeps_the_rules_has_no_finding() {
        let found = found(
            "pub trait Host: b::host::Base { fn name(&self) -> Option<String>; fn run(&self, c: Vec<(u8, u8)>) -> (); }",
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_port_outside_a_host_file_is_found() {
        let found = found_at("a/src/other.rs", "pub trait Host: b::host::Base {}");
        one(&found, "is not in a host.rs");
    }

    #[test]
    fn a_host_without_the_base_is_found() {
        one(&found("pub trait Host: Send {}"), "does not extend");
    }

    #[test]
    fn a_method_of_the_base_declared_again_is_found() {
        for method in ["bus", "settings"] {
            let found = found(&format!(
                "pub trait Host: b::host::Base {{ fn {method}(&self) -> u8; }}"
            ));
            one(&found, &format!("`{method}` is a method of the base"));
        }
    }

    #[test]
    fn a_host_on_the_base_of_a_service_keeps_the_same_rules() {
        let kept = found("pub trait Host: b::host::Reader { fn name(&self) -> u8; }");
        assert!(kept.is_empty(), "{kept:?}");
        let again = found("pub trait Host: b::host::Reader { fn bus(&self) -> u8; }");
        one(&again, "`bus` is a method of the base");
    }

    #[test]
    fn a_tuple_inside_a_return_type_is_found() {
        for ty in [
            "(u8, u8)",
            "Vec<(u8, u8)>",
            "Result<Option<(u8, u8)>, u8>",
            "Boxed<'_, Vec<(u8, u8)>>",
        ] {
            let found = found(&format!(
                "pub trait Host: b::host::Base {{ fn a(&self) -> {ty}; }}"
            ));
            one(&found, "`a` returns a tuple");
        }
    }

    #[test]
    fn a_tuple_behind_an_alias_of_the_file_is_found() {
        let found = found(
            "pub type Served = (u8, u8); pub trait Host: b::host::Base { fn a(&self) -> Served; }",
        );
        one(&found, "`a` returns a tuple");
    }

    #[test]
    fn a_guard_in_a_return_type_is_found() {
        for ty in [
            "MutexGuard<'_, u8>",
            "std::cell::Ref<'_, u8>",
            "Option<RwLockReadGuard<'_, u8>>",
        ] {
            let found = found(&format!(
                "pub trait Host: b::host::Base {{ fn a(&self) -> {ty}; }}"
            ));
            one(&found, "`a` returns a guard");
        }
    }
}
