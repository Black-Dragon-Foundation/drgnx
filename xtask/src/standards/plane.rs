//! The `no-blocking-on-plane` rule (prevention B, docs/develop/standards/concurrency.md "The control plane"): a file
//! that holds a control-plane thread's loop (`[control_plane] entries`) calls none of the blocking APIs the table names
//! (`apis`), except inside a closure given to a blocking class (`classes`: the work then runs on a thread of its own).
//! The runtime half is `saman::plane::check` in the owner crates' primitives; this half catches the call before a test
//! walks it.

use std::path::PathBuf;

use serde::Deserialize;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::Finding;

/// The rule's name.
pub const RULE: &str = "no-blocking-on-plane";

/// `[control_plane]`: the files of the control-plane threads, the APIs that wait, and the calls whose closures run off
/// the plane.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlPlane {
    #[serde(default)]
    pub entries: Vec<String>,
    /// Paths as a call is written, matched on their last segments (`draugr::run` matches `draugr::run(..)`).
    #[serde(default)]
    pub apis: Vec<String>,
    /// Calls whose closure arguments run on another thread (`off`, `file_effect`, `call`).
    #[serde(default)]
    pub classes: Vec<String>,
}

/// The findings of the table's entries, each file's text read by READ.
pub fn check(cp: &ControlPlane, read: &mut dyn FnMut(&str) -> Option<String>) -> Vec<Finding> {
    let mut out = Vec::new();
    for entry in &cp.entries {
        let finding = |line: usize, message: String| Finding {
            file: PathBuf::from(entry),
            line,
            id: "state".into(),
            rule: RULE.into(),
            message,
            krate: None,
        };
        let Some(file) = read(entry).and_then(|t| syn::parse_file(&t).ok()) else {
            out.push(finding(
                1,
                "a control-plane entry that cannot be read or parsed".into(),
            ));
            continue;
        };
        out.extend(
            calls(&file, cp)
                .into_iter()
                .map(|(line, m)| finding(line, m)),
        );
    }
    out
}

/// The banned calls in FILE outside a class's closure and outside tests: (line, why).
fn calls(file: &syn::File, cp: &ControlPlane) -> Vec<(usize, String)> {
    struct V<'a> {
        cp: &'a ControlPlane,
        off: u32,
        tests: u32,
        out: Vec<(usize, String)>,
    }
    impl V<'_> {
        fn class(&self, name: &str) -> bool {
            self.cp.classes.iter().any(|c| c == name)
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
            visit::visit_item_fn(self, f);
            self.tests -= u32::from(t);
        }
        fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
            let path = match &*c.func {
                syn::Expr::Path(p) => p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect::<Vec<_>>(),
                _ => vec![],
            };
            if self.off == 0
                && self.tests == 0
                && let Some(api) = self.cp.apis.iter().find(|a| ends_with(&path, a))
            {
                self.out.push((
                    c.func.span().start().line,
                    format!(
                        "`{api}` waits, on a control-plane thread: give it to a blocking class ({})",
                        self.cp.classes.join(", ")
                    ),
                ));
            }
            let to_class = path.last().is_some_and(|l| self.class(l));
            self.visit_expr(&c.func);
            for a in &c.args {
                let off = to_class && matches!(a, syn::Expr::Closure(_));
                self.off += u32::from(off);
                self.visit_expr(a);
                self.off -= u32::from(off);
            }
        }
        fn visit_expr_method_call(&mut self, c: &'ast syn::ExprMethodCall) {
            let to_class = self.class(&c.method.to_string());
            self.visit_expr(&c.receiver);
            for a in &c.args {
                let off = to_class && matches!(a, syn::Expr::Closure(_));
                self.off += u32::from(off);
                self.visit_expr(a);
                self.off -= u32::from(off);
            }
        }
    }
    let mut v = V {
        cp,
        off: 0,
        tests: 0,
        out: Vec::new(),
    };
    v.visit_file(file);
    v.out
}

/// Whether PATH (a call's segments) ends with the segments of API.
fn ends_with(path: &[String], api: &str) -> bool {
    let want: Vec<&str> = api.split("::").collect();
    path.len() >= want.len()
        && path[path.len() - want.len()..]
            .iter()
            .zip(&want)
            .all(|(p, w)| p == w)
}

/// Whether ATTRS hold `#[cfg(test)]` or `#[test]`.
fn test_attr(attrs: &[syn::Attribute]) -> bool {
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

    fn cp() -> ControlPlane {
        ControlPlane {
            entries: vec!["owner.rs".into()],
            apis: vec!["draugr::run".into(), "eitri::fs::remove_dir_all".into()],
            classes: vec!["off".into(), "file_effect".into()],
        }
    }

    // [D] a blocking API called on the plane is a finding; the same call in a class's closure, or in a test, is not
    #[test]
    fn a_wait_on_the_plane_is_a_finding_and_one_in_a_class_is_not() {
        let src = "fn turn(b: &B) {
                draugr::run(b, spec, d);
                q.file_effect(st, \"x\", move |b| eitri::fs::remove_dir_all(b, p), None);
                b.off(|b| draugr::run(b, spec, d));
            }
            #[cfg(test)] mod tests { fn t(b: &B) { draugr::run(b, s, d); } }";
        let got = calls(&syn::parse_file(src).unwrap(), &cp());
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, 2);
        assert!(got[0].1.contains("`draugr::run`"), "{got:?}");
    }
}
