//! The `project-write-past-safe-write` rule: a module that writes files of a project (`[project_writes] files`) writes
//! them through the safe write (`eitri::safe`) only. A call of a write that does not compare the file first (`apis`) is a
//! finding there, in every crate; a test's call is not. A module that begins to write files of a project is added to
//! `files` in the same change.

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::one_caller::{test_attr, use_paths};
use super::scan::Hit;
use super::table::ProjectWrites;

/// The rule's name.
pub const RULE: &str = "project-write-past-safe-write";

/// The calls in FILE (at REL) of a write that TABLE names, when REL is one of its modules: one hit each.
pub fn check(table: &ProjectWrites, rel: &str, file: &syn::File) -> Vec<Hit> {
    if !table.files.iter().any(|f| f == rel) {
        return vec![];
    }
    let mut imports = Vec::new();
    for item in &file.items {
        if let syn::Item::Use(u) = item {
            use_paths(&u.tree, &mut Vec::new(), &mut imports);
        }
    }
    let mut v = V {
        apis: &table.apis,
        imports: &imports,
        out: Vec::new(),
    };
    v.visit_file(file);
    v.out
}

struct V<'a> {
    apis: &'a [String],
    imports: &'a [Vec<String>],
    out: Vec<Hit>,
}

impl V<'_> {
    /// The write that the call PATH names: written out (`eitri::replace_file`), or a bare name a `use` brought in.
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
}

impl<'ast> Visit<'ast> for V<'_> {
    fn visit_attribute(&mut self, _a: &'ast syn::Attribute) {}
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if !test_attr(&m.attrs) {
            visit::visit_item_mod(self, m);
        }
    }
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        if !test_attr(&f.attrs) {
            visit::visit_item_fn(self, f);
        }
    }
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        if !test_attr(&f.attrs) {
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
                let message = format!(
                    "`{api}` writes a file of a project with no compare: use the safe write (eitri::safe::write) (docs/develop/standards/files.md)"
                );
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
