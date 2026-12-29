//! The `project-write-past-safe-write` rule: a module that writes files of a project (`[project_writes] files`) writes
//! them through the safe write (`eitri::safe`) only. A call of a write that does not compare the file first (`apis`) is a
//! finding there, in every crate; a test's call is not. A module that begins to write files of a project is added to
//! `files` in the same change.
//!
//! In a module that holds files with texts of the user (`[project_writes.removal] files`), a file is removed in the
//! functions `fns` only, the one rule of what may be deleted: each other use of one of its `apis` is a finding. A
//! rename, an exchange or a write can end a text too: `moves` are used in the functions `movers` only.
//!
//! A use is a call or the function as a value, by its path as written, by `crate::`, or by a name that a `use` gave it.

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::one_caller::test_attr;
use super::scan::Hit;
use super::table::ProjectWrites;

/// The rule's name.
pub const RULE: &str = "project-write-past-safe-write";

/// The uses in FILE (at REL, of crate KRATE) that TABLE refuses, when REL is one of its modules: one hit each.
pub fn check(table: &ProjectWrites, rel: &str, krate: &str, file: &syn::File) -> Vec<Hit> {
    let mut uses = Uses(Vec::new());
    uses.visit_file(file);
    let krate = krate.replace('-', "_");
    let mut out = Vec::new();
    let removal = &table.removal;
    for (files, apis, fns, says) in [
        (
            &table.files,
            &table.apis,
            None,
            "writes a file of a project with no compare: use the safe write (eitri::safe::write)",
        ),
        (
            &removal.files,
            &removal.apis,
            Some(&removal.fns),
            "removes a file that can hold a text of the user: use eitri::safe::dispose",
        ),
        (
            &removal.files,
            &removal.moves,
            Some(&removal.movers),
            "moves or writes over a file that can hold a text of the user outside the functions that may",
        ),
    ] {
        if files.iter().any(|f| f == rel) {
            let mut v = V {
                apis,
                imports: &uses.0,
                krate: &krate,
                fns: fns.map_or(&[][..], Vec::as_slice),
                says,
                out: &mut out,
            };
            v.visit_file(file);
        }
    }
    out
}

/// Each name that a `use` of the file brings in, with its full path.
struct Uses(Vec<(String, Vec<String>)>);

impl Uses {
    fn tree(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>) {
        match tree {
            syn::UseTree::Path(p) => {
                prefix.push(p.ident.to_string());
                self.tree(&p.tree, prefix);
                prefix.pop();
            }
            syn::UseTree::Name(n) => self.name(prefix, &n.ident, &n.ident),
            syn::UseTree::Rename(r) => self.name(prefix, &r.ident, &r.rename),
            syn::UseTree::Group(g) => {
                for t in &g.items {
                    self.tree(t, prefix);
                }
            }
            syn::UseTree::Glob(_) => {}
        }
    }

    /// IDENT below PREFIX, brought in as AS; `self` is the module PREFIX names.
    fn name(&mut self, prefix: &[String], ident: &syn::Ident, r#as: &syn::Ident) {
        let mut full = prefix.to_vec();
        let mut as_name = r#as.to_string();
        if ident == "self" {
            if as_name == "self" {
                as_name = prefix.last().cloned().unwrap_or_default();
            }
        } else {
            full.push(ident.to_string());
        }
        self.0.push((as_name, full));
    }
}

impl<'ast> Visit<'ast> for Uses {
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        self.tree(&u.tree, &mut Vec::new());
    }
}

struct V<'a> {
    apis: &'a [String],
    imports: &'a [(String, Vec<String>)],
    krate: &'a str,
    /// The functions whose uses are not findings.
    fns: &'a [String],
    says: &'a str,
    out: &'a mut Vec<Hit>,
}

impl V<'_> {
    /// The API that PATH names: written out (`eitri::replace_file`), or a name that a `use` brought in.
    fn api_of(&self, path: &[String]) -> Option<&str> {
        // the first name may be one a `use` brought in: `use std::fs;` makes `fs::write` the write of `std`
        let mut full: Vec<&str> = match self.imports.iter().find(|(n, _)| Some(n) == path.first()) {
            Some((_, i)) => i.iter().chain(&path[1..]).map(String::as_str).collect(),
            None => path.iter().map(String::as_str).collect(),
        };
        if let Some(first) = full.first_mut()
            && *first == "crate"
        {
            *first = self.krate;
        }
        self.apis.iter().map(String::as_str).find(|api| {
            let want: Vec<&str> = api.split("::").collect();
            full.ends_with(&want)
        })
    }

    /// Whether the function NAME is one whose uses are not findings.
    fn owns(&self, name: &syn::Ident) -> bool {
        self.fns.iter().any(|f| name == f)
    }
}

impl<'ast> Visit<'ast> for V<'_> {
    fn visit_attribute(&mut self, _a: &'ast syn::Attribute) {}
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if !test_attr(&m.attrs) {
            visit::visit_item_mod(self, m);
        }
    }
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        if !test_attr(&f.attrs) && !self.owns(&f.sig.ident) {
            visit::visit_item_fn(self, f);
        }
    }
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        if !test_attr(&f.attrs) && !self.owns(&f.sig.ident) {
            visit::visit_impl_item_fn(self, f);
        }
    }
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        // `unlinkat` with `REMOVEDIR` removes an empty folder only: no text goes with it
        let folder = c.args.iter().any(|a| {
            matches!(a, syn::Expr::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "REMOVEDIR"))
        });
        if folder {
            for a in &c.args {
                self.visit_expr(a);
            }
        } else {
            visit::visit_expr_call(self, c);
        }
    }
    fn visit_expr_path(&mut self, p: &'ast syn::ExprPath) {
        let path: Vec<String> = p
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        if let Some(api) = self.api_of(&path) {
            let message = format!("`{api}` {} (docs/develop/standards/files.md)", self.says);
            self.out.push(Hit {
                line: p.span().start().line,
                id: "files".into(),
                rule: RULE.into(),
                message,
            });
        }
        visit::visit_expr_path(self, p);
    }
}
