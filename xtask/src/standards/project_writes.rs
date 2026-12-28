//! The `project-write-past-safe-write` rule: a module that writes files of a project (`[project_writes] files`) writes
//! them through the safe write (`eitri::safe`) only. A call of a write that does not compare the file first (`apis`) is a
//! finding there, in every crate; a test's call is not. A module that begins to write files of a project is added to
//! `files` in the same change.
//!
//! In a module that holds files with texts of the user (`[project_writes.removal] files`), a file is removed in the
//! functions `fns` only, the one rule of what may be deleted: each other call of one of its `apis` is a finding.

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::one_caller::{test_attr, use_paths};
use super::scan::Hit;
use super::table::ProjectWrites;

/// The rule's name.
pub const RULE: &str = "project-write-past-safe-write";

/// The calls in FILE (at REL) that TABLE refuses, when REL is one of its modules: one hit each.
pub fn check(table: &ProjectWrites, rel: &str, file: &syn::File) -> Vec<Hit> {
    let mut imports = Vec::new();
    for item in &file.items {
        if let syn::Item::Use(u) = item {
            use_paths(&u.tree, &mut Vec::new(), &mut imports);
        }
    }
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
    ] {
        if files.iter().any(|f| f == rel) {
            let mut v = V {
                apis,
                imports: &imports,
                fns: fns.map_or(&[][..], Vec::as_slice),
                says,
                out: &mut out,
            };
            v.visit_file(file);
        }
    }
    out
}

struct V<'a> {
    apis: &'a [String],
    imports: &'a [Vec<String>],
    /// The functions whose calls are not findings.
    fns: &'a [String],
    says: &'a str,
    out: &'a mut Vec<Hit>,
}

impl V<'_> {
    /// The call that the call PATH names: written out (`eitri::replace_file`), or a bare name a `use` brought in.
    fn api_of(&self, path: &[String]) -> Option<&str> {
        // the first name may be one a `use` brought in: `use std::fs;` makes `fs::write` the write of `std`
        let full: Vec<&str> = match self
            .imports
            .iter()
            .map(|i| i.strip_suffix(&["self".to_owned()]).unwrap_or(i))
            .find(|i| i.last() == path.first())
        {
            Some(i) => i.iter().chain(&path[1..]).map(String::as_str).collect(),
            None => path.iter().map(String::as_str).collect(),
        };
        self.apis.iter().map(String::as_str).find(|api| {
            let want: Vec<&str> = api.split("::").collect();
            full.ends_with(&want)
        })
    }

    /// Whether the function NAME is one whose calls are not findings.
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
        if let syn::Expr::Path(p) = &*c.func {
            let path: Vec<String> = p
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            // `unlinkat` with `REMOVEDIR` removes an empty folder only: no text goes with it
            let folder = c.args.iter().any(|a| {
                matches!(a, syn::Expr::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "REMOVEDIR"))
            });
            if let Some(api) = self.api_of(&path).filter(|_| !folder) {
                let message = format!("`{api}` {} (docs/develop/standards/files.md)", self.says);
                self.out.push(Hit {
                    line: c.func.span().start().line,
                    id: "files".into(),
                    rule: RULE.into(),
                    message,
                });
            }
        }
        visit::visit_expr_call(self, c);
    }
}
