//! The `feature-off-built` rule: code behind `cfg(not(feature = ..))` is built by no stage that runs `--all-features`
//! (the clippy stage), so a crate that has such code must be marked `lean` in `standards.toml`: the `clippy-lean` stage
//! then builds it with its features off. A predicate is read in `cfg`, `cfg_attr` (its first argument) and `cfg!`, and
//! through `all`, `any` and `not`.

use proc_macro2::{Span, TokenStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Meta, Token};

use super::scan::Hit;
use super::table::Table;

pub fn check(file: &syn::File, table: &Table, krate: &str) -> Vec<Hit> {
    if table.is_lean(krate) {
        return Vec::new();
    }
    let mut v = FeatureOff { hits: Vec::new() };
    v.visit_file(file);
    v.hits
}

struct FeatureOff {
    hits: Vec<Hit>,
}

/// The comma-separated predicates in TOKENS.
fn args(tokens: TokenStream) -> Vec<Meta> {
    syn::parse::Parser::parse2(Punctuated::<Meta, Token![,]>::parse_terminated, tokens)
        .map(|p| p.into_iter().collect())
        .unwrap_or_default()
}

/// Whether PRED holds a `not(feature = ..)` at any depth.
fn has_not_feature(pred: &Meta) -> bool {
    let Meta::List(list) = pred else {
        return false;
    };
    if list.path.is_ident("not") {
        args(list.tokens.clone()).iter().any(has_feature)
    } else if list.path.is_ident("all") || list.path.is_ident("any") {
        args(list.tokens.clone()).iter().any(has_not_feature)
    } else {
        false
    }
}

/// Whether PRED is, or under `not`, `all` or `any` holds, a `feature = ..` test.
fn has_feature(pred: &Meta) -> bool {
    match pred {
        Meta::NameValue(nv) => nv.path.is_ident("feature"),
        Meta::List(list) => args(list.tokens.clone()).iter().any(has_feature),
        Meta::Path(_) => false,
    }
}

impl FeatureOff {
    /// TOKENS is the content of a `cfg(..)` or `cfg_attr(..)`: its first argument is the predicate.
    fn predicate(&mut self, tokens: TokenStream, span: Span) {
        if args(tokens).first().is_some_and(has_not_feature) {
            self.hits.push(Hit {
                line: span.start().line,
                id: "standards".into(),
                rule: "feature-off-built".into(),
                message: "code behind `cfg(not(feature = ..))` in a crate not marked `lean` in standards.toml: no stage builds it with the feature off"
                    .into(),
            });
        }
    }
}

impl<'ast> Visit<'ast> for FeatureOff {
    fn visit_attribute(&mut self, a: &'ast syn::Attribute) {
        if let Meta::List(list) = &a.meta
            && (list.path.is_ident("cfg") || list.path.is_ident("cfg_attr"))
        {
            self.predicate(list.tokens.clone(), a.span());
        }
        visit::visit_attribute(self, a);
    }

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if m.path.is_ident("cfg") {
            self.predicate(m.tokens.clone(), m.span());
        }
        visit::visit_macro(self, m);
    }
}
