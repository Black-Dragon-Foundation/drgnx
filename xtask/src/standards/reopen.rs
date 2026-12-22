//! `reopen-without-end`, a store rule (docs/develop/standards/store.md, "The scan rules"): test code that opens a store on
//! one path a second time with no end between. A store's lease refuses a second open, and a drop on a runtime only asks
//! the store thread to stop, so the lease goes free later: a test that drops and opens again meets `Leased` when the old
//! thread is slow (the store lease review: "joined ends; restart = end, then open").
//!
//! An open is a call of one of [`OPENS`] or [`OPEN_FNS`], or of a helper of the file: a function that opens (one of
//! those calls, or another helper) and has no end in its body. Its path is the call's argument text (spaces and a leading
//! `&` left out), so the same arguments are the same file. An end is a method call of [`ENDS`]; it ends what the
//! function opened before it. Each function is read on its own, its closures included. Product code is not read here:
//! a product store is the hub's, ended by its tree.

use std::collections::BTreeSet;

use proc_macro2::Span;
use syn::Expr;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::scan::Hit;
use super::state::is_test;

const RULE: &str = "reopen-without-end";

/// The calls that start a store thread or a writer on a file, which takes the file's lease (the type and the function).
const OPENS: &[(&str, &str)] = &[
    ("CoordDb", "spawn"),
    ("CoordDb", "spawn_with"),
    ("Door", "in_dir"),
    ("Writer", "spawn"),
    ("Writer", "spawn_with_hooks"),
    ("Store", "spawn"),
    ("Store", "spawn_on"),
    ("Store", "spawn_writes"),
    ("Store", "spawn_readers"),
];

/// The free functions that take a file's lease.
const OPEN_FNS: &[&str] = &["open_owned"];

/// The method calls that end a store and wait for its thread, so its lease is free when they return.
const ENDS: &[&str] = &["end", "shutdown", "close"];

/// The findings of the rule in FILE (SOURCE is its text; TEST_FILE: all of it is test code), with the standard's ID.
pub fn scan(file: &syn::File, source: &str, test_file: bool, id: &str) -> Vec<Hit> {
    let helpers = helpers(file);
    let mut v = Walk {
        lines: source.lines().collect(),
        helpers: &helpers,
        tests: u32::from(test_file),
        frames: Vec::new(),
        hits: Vec::new(),
        id,
    };
    v.visit_file(file);
    v.hits
}

/// What CALL opens: the callee's name, when it is one of the opens or a helper of the file.
fn callee(call: &syn::ExprCall, helpers: &BTreeSet<String>) -> Option<String> {
    let Expr::Path(p) = &*call.func else {
        return None;
    };
    let segs: Vec<String> = p
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    match segs.as_slice() {
        [.., ty, f] if OPENS.contains(&(ty.as_str(), f.as_str())) => Some(format!("{ty}::{f}")),
        [.., f] if OPEN_FNS.contains(&f.as_str()) => Some(f.clone()),
        [f] if helpers.contains(f) => Some(f.clone()),
        _ => None,
    }
}

/// The helpers of FILE: the functions that open and do not end, a helper's helper included.
fn helpers(file: &syn::File) -> BTreeSet<String> {
    let mut bodies = Bodies(Vec::new());
    bodies.visit_file(file);
    let mut found = BTreeSet::new();
    loop {
        let before = found.len();
        for (name, body) in &bodies.0 {
            if found.contains(name) {
                continue;
            }
            let mut c = Calls {
                helpers: &found,
                opens: false,
                ends: false,
            };
            c.visit_block(body);
            if c.opens && !c.ends {
                found.insert(name.clone());
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

/// Every function of the file with its body.
struct Bodies<'ast>(Vec<(String, &'ast syn::Block)>);

impl<'ast> Visit<'ast> for Bodies<'ast> {
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        self.0.push((f.sig.ident.to_string(), &f.block));
        visit::visit_item_fn(self, f);
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        self.0.push((f.sig.ident.to_string(), &f.block));
        visit::visit_impl_item_fn(self, f);
    }
}

/// Whether a body opens and whether it ends.
struct Calls<'a> {
    helpers: &'a BTreeSet<String>,
    opens: bool,
    ends: bool,
}

impl<'ast> Visit<'ast> for Calls<'_> {
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        self.opens |= callee(c, self.helpers).is_some();
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        self.ends |= ENDS.contains(&m.method.to_string().as_str());
        visit::visit_expr_method_call(self, m);
    }
}

struct Walk<'a> {
    lines: Vec<&'a str>,
    helpers: &'a BTreeSet<String>,
    /// Depth of test code the visit is in.
    tests: u32,
    /// What each enclosing function opened since its last end (callee and path), innermost last.
    frames: Vec<BTreeSet<String>>,
    hits: Vec<Hit>,
    id: &'a str,
}

impl Walk<'_> {
    /// The source text of SPAN, with no white space.
    fn text(&self, span: Span) -> String {
        let (s, e) = (span.start(), span.end());
        let mut out = String::new();
        for line in s.line..=e.line {
            let Some(l) = self.lines.get(line.wrapping_sub(1)) else {
                break;
            };
            let from = if line == s.line { s.column } else { 0 };
            let to = if line == e.line { e.column } else { usize::MAX };
            out.extend(l.chars().skip(from).take(to.saturating_sub(from)));
        }
        out.retain(|c| !c.is_whitespace());
        out
    }

    fn enter(&mut self, attrs: &[syn::Attribute]) -> bool {
        let test = is_test(attrs);
        self.tests += u32::from(test);
        test
    }
}

impl<'ast> Visit<'ast> for Walk<'_> {
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        let test = self.enter(&m.attrs);
        visit::visit_item_mod(self, m);
        self.tests -= u32::from(test);
    }

    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        let test = self.enter(&f.attrs);
        self.frames.push(BTreeSet::new());
        visit::visit_item_fn(self, f);
        self.frames.pop();
        self.tests -= u32::from(test);
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        let test = self.enter(&f.attrs);
        self.frames.push(BTreeSet::new());
        visit::visit_impl_item_fn(self, f);
        self.frames.pop();
        self.tests -= u32::from(test);
    }

    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if self.tests > 0
            && let Some(name) = callee(c, self.helpers)
        {
            let path = c
                .args
                .iter()
                .map(|a| self.text(a.span()).trim_start_matches('&').to_string())
                .collect::<Vec<_>>()
                .join(",");
            let fresh = self
                .frames
                .last_mut()
                .is_none_or(|opened| opened.insert(format!("{name}({path})")));
            if !fresh {
                self.hits.push(Hit {
                    line: c.span().start().line,
                    id: self.id.to_string(),
                    rule: RULE.to_string(),
                    message: format!(
                        "`{name}({path})` opens a store again with no end since its last open: a drop frees the \
                         lease later, so end it first (`end`, `shutdown` or `close`), or keep the one store"
                    ),
                });
            }
        }
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        visit::visit_expr_method_call(self, m);
        if ENDS.contains(&m.method.to_string().as_str())
            && let Some(opened) = self.frames.last_mut()
        {
            opened.clear();
        }
    }
}
