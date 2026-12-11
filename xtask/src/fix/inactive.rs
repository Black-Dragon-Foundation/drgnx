//! Code that this target does not compile: clippy never reports a site in it, so the fixer never sees it. This module
//! finds the items, impl items, statements and blocks whose `#[cfg(...)]` is false on Linux (a `target_os` other than
//! `linux`, `windows`, `not(unix)`), and asks each rule for its pattern's sites in their text. The report lists them.

use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, ImplItem, Item, Meta, Stmt, Token, TraitItem};

use super::Rule;
use super::span::Lines;

/// The lines (1 based) in TEXT where RULE finds a site inside code that is not compiled on Linux.
pub fn lines(rule: &dyn Rule, file: &syn::File, text: &str) -> Vec<usize> {
    let mut v = Finder {
        rule,
        lines: Lines::new(text),
        out: Vec::new(),
    };
    v.visit_file(file);
    v.out
}

struct Finder<'a> {
    rule: &'a dyn Rule,
    lines: Lines<'a>,
    out: Vec<usize>,
}

impl Finder<'_> {
    /// Whether the node with ATTRS and SPAN is code this target does not compile; if it is, its sites are recorded.
    fn take(&mut self, attrs: &[Attribute], span: proc_macro2::Span) -> bool {
        if !attrs.iter().any(is_inactive) {
            return false;
        }
        let range = self.lines.range(span);
        let start = range.start;
        let source = self.lines.text().get(range).unwrap_or_default();
        for off in self.rule.inactive_sites(source) {
            let line = self.lines.line_of(start + off);
            self.out.push(line);
        }
        true
    }
}

impl<'ast> Visit<'ast> for Finder<'_> {
    fn visit_item(&mut self, i: &'ast Item) {
        if !self.take(item_attrs(i), i.span()) {
            visit::visit_item(self, i);
        }
    }

    fn visit_impl_item(&mut self, i: &'ast ImplItem) {
        if !self.take(impl_item_attrs(i), i.span()) {
            visit::visit_impl_item(self, i);
        }
    }

    fn visit_trait_item(&mut self, i: &'ast TraitItem) {
        if !self.take(trait_item_attrs(i), i.span()) {
            visit::visit_trait_item(self, i);
        }
    }

    fn visit_stmt(&mut self, s: &'ast Stmt) {
        let attrs: &[Attribute] = match s {
            Stmt::Local(l) => &l.attrs,
            Stmt::Macro(m) => &m.attrs,
            _ => &[],
        };
        if !self.take(attrs, s.span()) {
            visit::visit_stmt(self, s);
        }
    }

    fn visit_expr(&mut self, e: &'ast Expr) {
        if !self.take(expr_attrs(e), e.span()) {
            visit::visit_expr(self, e);
        }
    }
}

fn item_attrs(i: &Item) -> &[Attribute] {
    match i {
        Item::Const(x) => &x.attrs,
        Item::Enum(x) => &x.attrs,
        Item::ExternCrate(x) => &x.attrs,
        Item::Fn(x) => &x.attrs,
        Item::ForeignMod(x) => &x.attrs,
        Item::Impl(x) => &x.attrs,
        Item::Macro(x) => &x.attrs,
        Item::Mod(x) => &x.attrs,
        Item::Static(x) => &x.attrs,
        Item::Struct(x) => &x.attrs,
        Item::Trait(x) => &x.attrs,
        Item::TraitAlias(x) => &x.attrs,
        Item::Type(x) => &x.attrs,
        Item::Union(x) => &x.attrs,
        Item::Use(x) => &x.attrs,
        _ => &[],
    }
}

fn impl_item_attrs(i: &ImplItem) -> &[Attribute] {
    match i {
        ImplItem::Const(x) => &x.attrs,
        ImplItem::Fn(x) => &x.attrs,
        ImplItem::Type(x) => &x.attrs,
        ImplItem::Macro(x) => &x.attrs,
        _ => &[],
    }
}

fn trait_item_attrs(i: &TraitItem) -> &[Attribute] {
    match i {
        TraitItem::Const(x) => &x.attrs,
        TraitItem::Fn(x) => &x.attrs,
        TraitItem::Type(x) => &x.attrs,
        TraitItem::Macro(x) => &x.attrs,
        _ => &[],
    }
}

fn expr_attrs(e: &Expr) -> &[Attribute] {
    match e {
        Expr::Block(x) => &x.attrs,
        Expr::Call(x) => &x.attrs,
        Expr::MethodCall(x) => &x.attrs,
        Expr::Macro(x) => &x.attrs,
        Expr::If(x) => &x.attrs,
        Expr::Match(x) => &x.attrs,
        Expr::Unsafe(x) => &x.attrs,
        Expr::Loop(x) => &x.attrs,
        Expr::ForLoop(x) => &x.attrs,
        _ => &[],
    }
}

/// Whether A is a `#[cfg(...)]` that is false on Linux.
fn is_inactive(a: &Attribute) -> bool {
    a.path().is_ident("cfg")
        && a.parse_args::<Meta>()
            .is_ok_and(|m| eval(&m) == Some(false))
}

/// A cfg predicate on Linux: `Some(true)` or `Some(false)` when only the OS and the family decide it, else `None`
/// (a feature, `test`, an architecture: unknown, so the code counts as compiled).
fn eval(m: &Meta) -> Option<bool> {
    match m {
        Meta::Path(p) if p.is_ident("unix") => Some(true),
        Meta::Path(p) if p.is_ident("windows") => Some(false),
        Meta::NameValue(nv) if nv.path.is_ident("target_os") => {
            Some(lit_str(&nv.value)? == "linux")
        }
        Meta::NameValue(nv) if nv.path.is_ident("target_family") => {
            Some(lit_str(&nv.value)? == "unix")
        }
        Meta::List(l) if l.path.is_ident("not") => Some(!eval(&l.parse_args::<Meta>().ok()?)?),
        Meta::List(l) if l.path.is_ident("all") || l.path.is_ident("any") => {
            let all = l.path.is_ident("all");
            let parts = l
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .ok()?;
            let vals: Vec<Option<bool>> = parts.iter().map(eval).collect();
            // `all` is false when one part is, `any` is true when one part is; else known only when every part is
            if vals.contains(&Some(!all)) {
                Some(!all)
            } else if vals.iter().all(|v| *v == Some(all)) {
                Some(all)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn lit_str(e: &Expr) -> Option<String> {
    match e {
        Expr::Lit(l) => match &l.lit {
            syn::Lit::Str(s) => Some(s.value()),
            _ => None,
        },
        _ => None,
    }
}
