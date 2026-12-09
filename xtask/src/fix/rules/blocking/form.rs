//! Whether a sync call in async code may become the callee's async form (docs/develop/standards/README.md, "The
//! fixer"). The fixer never guesses: the form is written only when both are proven, else the class run or a report
//! follows ([`super::class`]):
//! - **the form is the callee's own.** rustc's note "… defined here" points at the callee's definition. The form
//!   (`NAME_async`, or the name [`super::async_name`] gives) must be defined in the same container: the same module for
//!   a free function, the same impl or trait for a method or an associated function, with the same receiver kind. A
//!   pair of the same names elsewhere in the tree says nothing;
//! - **the call reaches it as written.** A method call (`x.NAME(…)`) reaches any method of the same impl or trait. A
//!   path call (`a::m::NAME(…)`, `Type::NAME(…)`) reaches it when the segment before the name is that container (the
//!   module's name, the impl's type, the trait, or `Self` in an impl). A bare call (`NAME(…)`) reaches it when the
//!   call is in that same module of the same file, or when one `use` that holds the call imports both names from one
//!   path that ends in that module's name (`use eitri::fs::{write, write_async}`). A glob, a rename, `self` or `super`
//!   proves nothing.

use std::ops::Range;
use std::path::Path;

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{FnArg, Item, Signature, UseTree};

use super::super::super::Tree;
use super::super::super::span::Lines;

/// One call site, as the proof reads it.
pub(super) struct Site<'a> {
    /// The caller's file, and where the call starts in it.
    pub caller: &'a Path,
    pub at: usize,
    pub name: &'a str,
    /// The form's name.
    pub form: String,
    pub method_call: bool,
    /// The path segment before the name (`fs` in `eitri::fs::write`); None for a bare name or a method call.
    pub qualifier: Option<&'a str>,
    /// The callee's definition: its file and a byte inside it (rustc's note).
    pub defined_at: Option<(&'a Path, usize)>,
}

/// A scope that holds functions.
#[derive(Clone, Debug, PartialEq)]
enum Container {
    /// A module: the bytes of an inline module's body (None: the file itself), and its name.
    Module(Option<Range<usize>>, String),
    /// An impl (its type's last segment) or a trait (its name).
    Owner(String),
}

/// The form's name when SITE may call it, else None.
pub(super) fn proven(tree: &Tree<'_>, site: &Site<'_>) -> Option<String> {
    let (def_file, def_at) = site.defined_at?;
    let src = tree.source(def_file).ok()?;
    let parsed = src.parsed.as_ref()?;
    let lines = Lines::new(&src.text);
    let module = module_name(tree, def_file)?;
    let mut finder = Finder {
        lines: &lines,
        name: site.name,
        form: &site.form,
        at: def_at,
        mods: vec![(None, module)],
        found: None,
    };
    finder.scan(&parsed.items);
    visit::visit_file(&mut finder, parsed);
    let (container, receiver) = finder.found?;
    if site.method_call && !receiver {
        return None;
    }
    let reached = match (&container, site.method_call, site.qualifier) {
        (Container::Owner(_), true, _) => true,
        (_, true, _) => false,
        (Container::Owner(owner), false, Some(q)) => q == owner || q == "Self",
        (Container::Module(_, name), false, Some(q)) => q == name,
        (Container::Owner(_), false, None) => false,
        (Container::Module(range, name), false, None) => {
            same_module(tree, site, def_file, range.as_ref()) || imported(tree, site, name)
        }
    };
    reached.then(|| site.form.clone())
}

/// The name a `use` path gives the module of FILE: its stem; the folder for `mod.rs`; the package's folder (as a crate
/// name) for `lib.rs` and `main.rs`.
fn module_name(tree: &Tree<'_>, file: &Path) -> Option<String> {
    let stem = file.file_stem()?.to_str()?;
    let name = match stem {
        "mod" => file.parent()?.file_name()?.to_str()?.to_string(),
        "lib" | "main" => tree.package_dir(file)?.file_name()?.to_str()?.to_string(),
        s => s.to_string(),
    };
    Some(name.replace('-', "_"))
}

/// Finds the container of the function NAME whose definition holds AT, and whether FORM is beside it with the same
/// receiver kind: the container and whether that pair has a receiver.
struct Finder<'a> {
    lines: &'a Lines<'a>,
    name: &'a str,
    form: &'a str,
    at: usize,
    /// The modules around the walk, innermost last.
    mods: Vec<(Option<Range<usize>>, String)>,
    found: Option<(Container, bool)>,
}

fn has_receiver(sig: &Signature) -> bool {
    matches!(sig.inputs.first(), Some(FnArg::Receiver(_)))
}

impl Finder<'_> {
    /// The functions of one container: (signature, the bytes of the whole function).
    fn pair(&mut self, container: Container, fns: &[(&Signature, Range<usize>)]) {
        if self.found.is_some() {
            return;
        }
        let Some((sig, _)) = fns
            .iter()
            .find(|(s, r)| s.ident == self.name && r.contains(&self.at))
        else {
            return;
        };
        let receiver = has_receiver(sig);
        if fns
            .iter()
            .any(|(s, _)| s.ident == self.form && has_receiver(s) == receiver)
        {
            self.found = Some((container, receiver));
        }
    }

    /// The free functions of a module's ITEMS.
    fn scan(&mut self, items: &[Item]) {
        let fns: Vec<(&Signature, Range<usize>)> = items
            .iter()
            .filter_map(|i| match i {
                Item::Fn(f) => Some((&f.sig, self.lines.range(f.span()))),
                _ => None,
            })
            .collect();
        if let Some((range, name)) = self.mods.last().cloned() {
            self.pair(Container::Module(range, name), &fns);
        }
    }
}

impl<'ast> Visit<'ast> for Finder<'_> {
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if let Some((brace, items)) = &m.content {
            let body = self.lines.range(brace.span.join());
            self.mods.push((Some(body), m.ident.to_string()));
            self.scan(items);
            visit::visit_item_mod(self, m);
            self.mods.pop();
        }
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if let syn::Type::Path(p) = &*i.self_ty
            && let Some(last) = p.path.segments.last()
        {
            let fns: Vec<(&Signature, Range<usize>)> = i
                .items
                .iter()
                .filter_map(|it| match it {
                    syn::ImplItem::Fn(f) => Some((&f.sig, self.lines.range(f.span()))),
                    _ => None,
                })
                .collect();
            self.pair(Container::Owner(last.ident.to_string()), &fns);
        }
        visit::visit_item_impl(self, i);
    }

    fn visit_item_trait(&mut self, t: &'ast syn::ItemTrait) {
        let fns: Vec<(&Signature, Range<usize>)> = t
            .items
            .iter()
            .filter_map(|it| match it {
                syn::TraitItem::Fn(f) => Some((&f.sig, self.lines.range(f.span()))),
                _ => None,
            })
            .collect();
        self.pair(Container::Owner(t.ident.to_string()), &fns);
        visit::visit_item_trait(self, t);
    }
}

/// The inline modules of a file: the bytes of each body.
fn inline_mods(items: &[Item], lines: &Lines<'_>, out: &mut Vec<Range<usize>>) {
    for i in items {
        if let Item::Mod(m) = i
            && let Some((brace, inner)) = &m.content
        {
            out.push(lines.range(brace.span.join()));
            inline_mods(inner, lines, out);
        }
    }
}

/// The innermost inline module of a file (by its ITEMS) that holds AT; None for the file itself.
fn innermost(items: &[Item], lines: &Lines<'_>, at: usize) -> Option<Range<usize>> {
    let mut mods = Vec::new();
    inline_mods(items, lines, &mut mods);
    mods.into_iter()
        .filter(|r| r.contains(&at))
        .min_by_key(|r| r.end - r.start)
}

/// Whether the call of SITE is in the module (RANGE in DEF_FILE) that defines the pair.
fn same_module(
    tree: &Tree<'_>,
    site: &Site<'_>,
    def_file: &Path,
    range: Option<&Range<usize>>,
) -> bool {
    if site.caller != def_file {
        return false;
    }
    let Ok(src) = tree.source(site.caller) else {
        return false;
    };
    let Some(parsed) = &src.parsed else {
        return false;
    };
    let lines = Lines::new(&src.text);
    innermost(&parsed.items, &lines, site.at).as_ref() == range
}

/// One name a `use` brings in: the path before it, and whether it is renamed.
struct Imported {
    path: Vec<String>,
    leaf: String,
    renamed: bool,
}

fn flatten(tree: &UseTree, prefix: &mut Vec<String>, out: &mut Vec<Imported>) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            flatten(&p.tree, prefix, out);
            prefix.pop();
        }
        UseTree::Name(n) => out.push(Imported {
            path: prefix.clone(),
            leaf: n.ident.to_string(),
            renamed: false,
        }),
        UseTree::Rename(r) => out.push(Imported {
            path: prefix.clone(),
            leaf: r.ident.to_string(),
            renamed: true,
        }),
        UseTree::Glob(_) => {}
        UseTree::Group(g) => {
            for t in &g.items {
                flatten(t, prefix, out);
            }
        }
    }
}

/// The `use` items of a file whose scope holds AT: those of the call's own module, and those in a block around it.
struct Uses<'a> {
    lines: &'a Lines<'a>,
    at: usize,
    module: Option<Range<usize>>,
    /// The module the walk is in (None: the file).
    current: Vec<Option<Range<usize>>>,
    /// The blocks the walk is in (since the module), and how many of them hold AT.
    blocks: (usize, usize),
    out: Vec<Imported>,
}

impl<'ast> Visit<'ast> for Uses<'_> {
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if let Some((brace, _)) = &m.content {
            self.current.push(Some(self.lines.range(brace.span.join())));
            let blocks = std::mem::take(&mut self.blocks);
            visit::visit_item_mod(self, m);
            self.blocks = blocks;
            self.current.pop();
        }
    }

    fn visit_block(&mut self, b: &'ast syn::Block) {
        let holds = usize::from(self.lines.range(b.span()).contains(&self.at));
        self.blocks = (self.blocks.0 + 1, self.blocks.1 + holds);
        visit::visit_block(self, b);
        self.blocks = (self.blocks.0 - 1, self.blocks.1 - holds);
    }

    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        // the call's own module, outside any block, or a block around the call (every block the walk is in holds it)
        let here = self.current.last().cloned().flatten();
        if here == self.module && self.blocks.0 == self.blocks.1 {
            flatten(&u.tree, &mut Vec::new(), &mut self.out);
        }
    }
}

/// Whether one `use` in scope at the call of SITE imports both the name and its form from one path that ends in the
/// module NAME.
fn imported(tree: &Tree<'_>, site: &Site<'_>, module: &str) -> bool {
    let Ok(src) = tree.source(site.caller) else {
        return false;
    };
    let Some(parsed) = &src.parsed else {
        return false;
    };
    let lines = Lines::new(&src.text);
    let mut uses = Uses {
        lines: &lines,
        at: site.at,
        module: innermost(&parsed.items, &lines, site.at),
        current: vec![None],
        blocks: (0, 0),
        out: Vec::new(),
    };
    uses.visit_file(parsed);
    let from = |leaf: &str| -> Vec<&Vec<String>> {
        uses.out
            .iter()
            .filter(|i| i.leaf == leaf && !i.renamed)
            .map(|i| &i.path)
            .collect()
    };
    let (names, forms) = (from(site.name), from(&site.form));
    names
        .iter()
        .any(|p| p.last().is_some_and(|l| l == module) && forms.contains(p))
}
