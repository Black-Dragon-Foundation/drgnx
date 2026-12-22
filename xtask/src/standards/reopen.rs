//! `reopen-without-end`, a store rule (docs/develop/standards/store.md, "The scan rules"): test code that opens a store on
//! one path a second time with no end between. A store's lease refuses a second open, and a drop on a runtime only asks
//! the store thread to stop, so the lease goes free later: a test that drops and opens again meets `Leased` when the old
//! thread is slow (the store lease review: "joined ends; restart = end, then open").
//!
//! An open is a call of one of [`OPENS`] or [`OPEN_FNS`], or of a helper of the file: a function that opens (one of
//! those calls, or another helper) and has no end in its body. Its path is the call's argument text (spaces and a leading
//! `&` left out), so the same arguments are the same file. An end is a call (a method or a function) named in [`ENDS`]
//! or starting with `end_` (`end_now`, `end_test`), or of an end helper of the file: a function with an end in its body.
//! It ends what the function opened before it. Each function is read on its own, its closures included. Product code is
//! not read here: a product store is the hub's, ended by its tree. The rule is enforced in every crate.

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

/// The calls that end a store and wait for its thread, so its lease is free when they return (and every `end_…`).
const ENDS: &[&str] = &["end", "shutdown", "close"];

/// Whether a call of NAME ends a store.
fn is_end(name: &str) -> bool {
    ENDS.contains(&name) || name.starts_with("end_")
}

/// The file's helpers: the functions that open and do not end, and the functions that end.
#[derive(Default, PartialEq)]
struct Helpers {
    opens: BTreeSet<String>,
    ends: BTreeSet<String>,
}

impl Helpers {
    /// Whether CALL ends a store: a function named as an end, or an end helper of the file.
    fn ends(&self, call: &syn::ExprCall) -> bool {
        let Expr::Path(p) = &*call.func else {
            return false;
        };
        let segs = &p.path.segments;
        segs.last().is_some_and(|s| is_end(&s.ident.to_string()))
            || (segs.len() == 1 && self.ends.contains(&segs[0].ident.to_string()))
    }
}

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
fn callee(call: &syn::ExprCall, helpers: &Helpers) -> Option<String> {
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
        [f] if helpers.opens.contains(f) => Some(f.clone()),
        _ => None,
    }
}

/// The helpers of FILE, a helper's helper included.
fn helpers(file: &syn::File) -> Helpers {
    let mut bodies = Bodies(Vec::new());
    bodies.visit_file(file);
    let mut found = Helpers::default();
    loop {
        let mut next = Helpers::default();
        for (name, body) in &bodies.0 {
            let mut c = Calls {
                helpers: &found,
                opens: false,
                ends: false,
            };
            c.visit_block(body);
            if c.ends {
                next.ends.insert(name.clone());
            } else if c.opens {
                next.opens.insert(name.clone());
            }
        }
        if next == found {
            return found;
        }
        found = next;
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
    helpers: &'a Helpers,
    opens: bool,
    ends: bool,
}

impl<'ast> Visit<'ast> for Calls<'_> {
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        self.opens |= callee(c, self.helpers).is_some();
        self.ends |= self.helpers.ends(c);
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        self.ends |= is_end(&m.method.to_string());
        visit::visit_expr_method_call(self, m);
    }
}

struct Walk<'a> {
    lines: Vec<&'a str>,
    helpers: &'a Helpers,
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

    /// An end: what the function opened before it is ended.
    fn ended(&mut self) {
        if let Some(opened) = self.frames.last_mut() {
            opened.clear();
        }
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
        if self.helpers.ends(c) {
            self.ended();
        }
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        visit::visit_expr_method_call(self, m);
        if is_end(&m.method.to_string()) {
            self.ended();
        }
    }
}
