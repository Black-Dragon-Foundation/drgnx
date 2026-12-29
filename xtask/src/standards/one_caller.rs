//! The `one-caller` rule (the manager, 2026-12-22, after three whole-file-system syncs on work paths: the merge's, the
//! orderly stop's and the artifact commit's): an API whose time follows what other writers left (a `syncfs` writes every
//! dirty page of the file system) is called from one function only, the one its `[[one_caller]]` row names. An API with
//! a few real callers has a row for each (`Home::found`: only what searches for a project). Any other call outside the
//! API's own crate is a finding, in every crate; a test's call is not.

use serde::Deserialize;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::scan::Hit;

/// The rule's name.
pub const RULE: &str = "one-caller";

/// `[[one_caller]]`: the API (as a call is written, matched on its last segments: `eitri::sync_fs` matches
/// `eitri::sync_fs(..)`), the one file and function that may call it, and why only that one.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OneCaller {
    pub api: String,
    pub file: String,
    pub caller: String,
    #[serde(default)]
    pub why: String,
}

/// The calls in FILE (at REL, of crate KRATE) of an API a row of ROWS names, outside the row's caller: one hit each.
pub fn check(rows: &[OneCaller], rel: &str, krate: &str, file: &syn::File) -> Vec<Hit> {
    // the API's own crate defines and wraps it
    let rows: Vec<&OneCaller> = rows
        .iter()
        .filter(|r| r.api.split("::").next() != Some(krate))
        .collect();
    if rows.is_empty() {
        return vec![];
    }
    let mut imports = Vec::new();
    for item in &file.items {
        if let syn::Item::Use(u) = item {
            use_paths(&u.tree, &mut Vec::new(), &mut imports);
        }
    }
    let mut v = V {
        rows: &rows,
        rel,
        imports: &imports,
        tests: 0,
        func: Vec::new(),
        out: Vec::new(),
    };
    v.visit_file(file);
    v.out
}

struct V<'a> {
    rows: &'a [&'a OneCaller],
    rel: &'a str,
    imports: &'a [Vec<String>],
    tests: u32,
    func: Vec<String>,
    out: Vec<Hit>,
}

impl<'a> V<'a> {
    /// The row whose API the call PATH names: written out (`eitri::sync_fs`), or a bare name a `use` brought in.
    fn api_of(&self, path: &[String]) -> Option<&'a OneCaller> {
        self.rows.iter().copied().find(|r| {
            let want: Vec<&str> = r.api.split("::").collect();
            let tail = path.len() >= want.len()
                && path[path.len() - want.len()..]
                    .iter()
                    .zip(&want)
                    .all(|(p, w)| p == w);
            let imported = path.len() == 1
                && want.last().copied() == path.last().map(String::as_str)
                && self
                    .imports
                    .iter()
                    .any(|i| i.iter().map(String::as_str).eq(want.iter().copied()));
            tail || imported
        })
    }
}

impl<'ast> Visit<'ast> for V<'_> {
    fn visit_attribute(&mut self, _a: &'ast syn::Attribute) {}
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        let t = test_attr(&m.attrs);
        self.tests += u32::from(t);
        visit::visit_item_mod(self, m);
        self.tests -= u32::from(t);
    }
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        let t = test_attr(&f.attrs);
        self.tests += u32::from(t);
        self.func.push(f.sig.ident.to_string());
        visit::visit_item_fn(self, f);
        self.func.pop();
        self.tests -= u32::from(t);
    }
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        let t = test_attr(&f.attrs);
        self.tests += u32::from(t);
        self.func.push(f.sig.ident.to_string());
        visit::visit_impl_item_fn(self, f);
        self.func.pop();
        self.tests -= u32::from(t);
    }
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if let syn::Expr::Path(p) = &*c.func {
            let path: Vec<String> = p
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            if self.tests == 0
                && let Some(row) = self.api_of(&path)
            {
                // an API may have several callers: a row each
                let mine = || self.rows.iter().filter(|r| r.api == row.api);
                let allowed =
                    mine().any(|r| self.rel == r.file && self.func.last() == Some(&r.caller));
                if !allowed {
                    let callers: Vec<String> = mine()
                        .map(|r| format!("`{}` in {}", r.caller, r.file))
                        .collect();
                    self.out.push(Hit {
                        line: c.func.span().start().line,
                        id: "files".into(),
                        rule: RULE.into(),
                        message: format!(
                            "`{}` is called only from {} ({}): find another way here",
                            row.api,
                            callers.join(", "),
                            row.why
                        ),
                    });
                }
            }
        }
        visit::visit_expr_call(self, c);
    }
}

/// Every full path TREE brings in, PREFIX before it, into OUT (`use a::{b, c::d}` gives `a::b` and `a::c::d`).
pub(super) fn use_paths(tree: &syn::UseTree, prefix: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    match tree {
        syn::UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            use_paths(&p.tree, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Name(n) => {
            let mut full = prefix.clone();
            full.push(n.ident.to_string());
            out.push(full);
        }
        syn::UseTree::Group(g) => {
            for t in &g.items {
                use_paths(t, prefix, out);
            }
        }
        syn::UseTree::Rename(_) | syn::UseTree::Glob(_) => {}
    }
}

/// Whether ATTRS hold `#[cfg(test)]` or `#[test]`.
pub(super) fn test_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || (a.path().is_ident("cfg")
                && a.parse_args::<syn::Path>()
                    .is_ok_and(|p| p.is_ident("test")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<OneCaller> {
        vec![OneCaller {
            api: "eitri::sync_fs".into(),
            file: "crates/hub/sleipnir/src/sync/outputs/durable.rs".into(),
            caller: "sync_durable".into(),
            why: "the quiet-band sync".into(),
        }]
    }

    // [D] pure: an API with two rows has two callers; a third function is a finding that names both
    #[test]
    fn an_api_with_two_rows_has_two_callers() {
        let mut rows = rows();
        rows.push(OneCaller {
            api: "eitri::sync_fs".into(),
            file: "crates/hub/sleipnir/src/sync/outputs/durable.rs".into(),
            caller: "sync_end".into(),
            why: "the end".into(),
        });
        let file = "fn sync_durable(b: &B) { eitri::sync_fs(b, r); }
            fn sync_end(b: &B) { eitri::sync_fs(b, r); }
            fn other(b: &B) { eitri::sync_fs(b, r); }";
        let got = check(
            &rows,
            "crates/hub/sleipnir/src/sync/outputs/durable.rs",
            "sleipnir",
            &syn::parse_file(file).unwrap(),
        );
        assert_eq!(got.iter().map(|h| h.line).collect::<Vec<_>>(), [3]);
        assert!(got[0].message.contains("sync_durable") && got[0].message.contains("sync_end"));
    }

    // [D] pure: the named function's call is no finding; a call in another function of that file, a call in another
    // file, and an imported bare call are findings; a test's call and the API crate's own are not
    #[test]
    fn only_the_named_caller_may_call_the_api() {
        let durable = "pub fn sync_durable(b: &B, root: &Path) { eitri::sync_fs(b, root); }
            fn other(b: &B, root: &Path) { eitri::sync_fs(b, root); }";
        let got = check(
            &rows(),
            "crates/hub/sleipnir/src/sync/outputs/durable.rs",
            "sleipnir",
            &syn::parse_file(durable).unwrap(),
        );
        assert_eq!(
            got.iter().map(|h| h.line).collect::<Vec<_>>(),
            [2],
            "{:?}",
            lines(&got)
        );
        let store = "use eitri::sync_fs;
            impl P { fn place(&self, b: &B) { sync_fs(b, &self.part); eitri::sync_fs(b, &self.part); } }
            #[cfg(test)] mod tests { fn t(b: &B) { eitri::sync_fs(b, p); } }";
        let got = check(
            &rows(),
            "crates/hub/sleipnir/src/artifact/store.rs",
            "sleipnir",
            &syn::parse_file(store).unwrap(),
        );
        assert_eq!(got.len(), 2, "{:?}", lines(&got));
        assert!(
            got.iter()
                .all(|h| h.rule == RULE && h.message.contains("sync_durable"))
        );
        let own = "pub fn sync_fs(_b: &B, dir: &Path) { write::sync_fs(dir) } fn x(b: &B) { crate::sync_fs(b, d); }";
        assert!(
            check(
                &rows(),
                "crates/hub/eitri/src/lib.rs",
                "eitri",
                &syn::parse_file(own).unwrap()
            )
            .is_empty()
        );
    }

    fn lines(h: &[Hit]) -> Vec<(usize, &str)> {
        h.iter().map(|h| (h.line, h.message.as_str())).collect()
    }
}
