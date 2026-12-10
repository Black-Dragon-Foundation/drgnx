//! Rule `unblock`: the reverse of `blocking`. A function that takes the token but has no blocking step left gives it
//! up, and its callers stop passing it. The compiler drives it, and the rounds repeat it until nothing changes:
//! - `unused_variables` at a parameter of the type `&Blocking`: the parameter goes (`_b`, a deliberate proof that the
//!   function waits, is never warned and stays);
//! - E0061 ("this function takes N arguments but N+1 arguments were supplied") at a call: the one argument that is a
//!   token name goes. In the next round the caller's own token may be unused, and so on up the call graph.
//!
//! - `unused_variables` at a token parameter of a closure: the closure keeps it as `_b` (the callee gives it).
//!
//! A parameter goes only when it is unused in every scope the fixer knows (the workspace with every feature, and the
//! shipped build, `--ship`): code under `cfg(feature = "test-hooks")` may read what the other feature set leaves unused.
//! A scope that does not compile the parameter's package has no say; one that compiles it and reads the parameter vetoes
//! the edit, and the site is reported.
//!
//! What it cannot decide it reports: a method of a trait (its declaration and every impl are one unit), a call with
//! an extra argument that is not one token.

use std::ops::Range;

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, ExprCall, ExprClosure, ExprMethodCall, FnArg, Pat, Signature};

use super::super::super::span::Lines;
use super::super::super::{Diag, Edit, Outcome, Rule, Tree};
use super::{arities, is_token_name, is_token_type};

/// The rule.
pub struct Unblock;

impl Rule for Unblock {
    fn name(&self) -> &'static str {
        "unblock"
    }

    fn lints(&self) -> &[&'static str] {
        &["unused_variables", "E0061"]
    }

    fn clippy_fix(&self) -> bool {
        false
    }

    /// A token that one feature set uses is not unused: the parameter goes only when no scope reads it.
    fn every_scope(&self) -> &[&'static str] {
        &["unused_variables"]
    }

    fn edits(
        &self,
        d: &Diag,
        _all: &[Diag],
        file: &syn::File,
        text: &str,
        _tree: &Tree<'_>,
    ) -> Outcome {
        let lines = Lines::new(text);
        match d.code.as_str() {
            "unused_variables" => unused_param(d, file, &lines),
            "E0061" => extra_argument(d, file, &lines),
            _ => Outcome::Skip,
        }
    }
}

/// Where in the file the diagnostic's span lies, inside RANGE.
fn within(at: &Range<usize>, range: &Range<usize>) -> bool {
    range.start <= at.start && at.end <= range.end
}

/// The bytes that take item I out of a list of ITEMS (each item's range) between the brackets OPEN_END and CLOSE_START:
/// the item and the comma after it, or (the last of several) the comma before it, or (the only one) everything between
/// the brackets.
fn removal(items: &[Range<usize>], i: usize, open_end: usize, close_start: usize) -> Range<usize> {
    if items.len() == 1 {
        open_end..close_start
    } else if i + 1 < items.len() {
        items[i].start..items[i + 1].start
    } else {
        items[i - 1].end..items[i].end
    }
}

fn delete(d: &Diag, range: Range<usize>) -> Edit {
    Edit {
        file: d.file.clone(),
        range,
        text: String::new(),
    }
}

/// What the unused variable is.
enum Site {
    /// A parameter of a function: the bytes that take it out.
    Param(Range<usize>),
    /// A parameter of a method of a trait, or of an impl of one.
    Trait,
    /// A closure's parameter: where its name starts (the closure keeps the parameter, for the callee gives it).
    Closure(usize),
}

struct Params<'a> {
    lines: &'a Lines<'a>,
    at: Range<usize>,
    /// For each impl or trait the visit is in: whether it is a trait's. A function body pushes `false`.
    traits: Vec<bool>,
    site: Option<Site>,
}

impl Params<'_> {
    fn sig(&mut self, sig: &Signature) {
        if self.site.is_some() {
            return;
        }
        let items: Vec<Range<usize>> = sig
            .inputs
            .iter()
            .map(|a| self.lines.range(a.span()))
            .collect();
        for (i, a) in sig.inputs.iter().enumerate() {
            let FnArg::Typed(t) = a else { continue };
            let Pat::Ident(p) = &*t.pat else { continue };
            if !is_token_type(&t.ty) || !within(&self.at, &self.lines.range(p.ident.span())) {
                continue;
            }
            self.site = Some(if self.traits.last().copied().unwrap_or(false) {
                Site::Trait
            } else {
                Site::Param(removal(
                    &items,
                    i,
                    self.lines.range(sig.paren_token.span.open()).end,
                    self.lines.range(sig.paren_token.span.close()).start,
                ))
            });
        }
    }
}

impl<'ast> Visit<'ast> for Params<'_> {
    fn visit_item_fn(&mut self, i: &'ast syn::ItemFn) {
        self.sig(&i.sig);
        visit::visit_item_fn(self, i);
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        self.traits.push(i.trait_.is_some());
        visit::visit_item_impl(self, i);
        self.traits.pop();
    }

    fn visit_item_trait(&mut self, i: &'ast syn::ItemTrait) {
        self.traits.push(true);
        visit::visit_item_trait(self, i);
        self.traits.pop();
    }

    fn visit_impl_item_fn(&mut self, i: &'ast syn::ImplItemFn) {
        self.sig(&i.sig);
        self.traits.push(false);
        visit::visit_impl_item_fn(self, i);
        self.traits.pop();
    }

    fn visit_trait_item_fn(&mut self, i: &'ast syn::TraitItemFn) {
        self.sig(&i.sig);
        self.traits.push(false);
        visit::visit_trait_item_fn(self, i);
        self.traits.pop();
    }

    fn visit_expr_closure(&mut self, c: &'ast ExprClosure) {
        for input in &c.inputs {
            let (pat, typed) = match input {
                Pat::Type(t) => (&*t.pat, is_token_type(&t.ty)),
                p => (p, false),
            };
            if let Pat::Ident(p) = pat
                && (typed || is_token_name(&p.ident.to_string()))
                && within(&self.at, &self.lines.range(p.ident.span()))
                && self.site.is_none()
            {
                self.site = Some(Site::Closure(self.lines.range(p.ident.span()).start));
            }
        }
        visit::visit_expr_closure(self, c);
    }
}

/// `unused_variables` at a token parameter: the parameter goes.
fn unused_param(d: &Diag, file: &syn::File, lines: &Lines<'_>) -> Outcome {
    let mut p = Params {
        lines,
        at: d.byte_start..d.byte_end,
        traits: Vec::new(),
        site: None,
    };
    p.visit_file(file);
    match p.site {
        Some(Site::Param(range)) => Outcome::Edit(vec![delete(d, range)]),
        Some(Site::Trait) => Outcome::Report(
            "a method of a trait takes a token it does not use: drop it from the declaration and every impl by hand"
                .into(),
        ),
        // the callee gives the closure its parameter, so the closure keeps it: `_b`, a token it holds and does not use
        Some(Site::Closure(at)) => Outcome::Edit(vec![Edit {
            file: d.file.clone(),
            range: at..at,
            text: "_".into(),
        }]),
        // not a token: another lint's business
        None => Outcome::Skip,
    }
}

/// The arguments of the call at a diagnostic.
struct Args {
    /// Each argument's bytes, and whether it is a token's name.
    items: Vec<(Range<usize>, bool)>,
    open_end: usize,
    close_start: usize,
}

struct Calls<'a> {
    lines: &'a Lines<'a>,
    at: Range<usize>,
    found: Option<Args>,
}

impl Calls<'_> {
    fn record(
        &mut self,
        args: &syn::punctuated::Punctuated<Expr, syn::Token![,]>,
        paren: &syn::token::Paren,
    ) {
        let is_token = |e: &Expr| {
            matches!(e, Expr::Path(p) if p.qself.is_none()
                && p.path.get_ident().is_some_and(|i| is_token_name(&i.to_string())))
        };
        self.found = Some(Args {
            items: args
                .iter()
                .map(|e| (self.lines.range(e.span()), is_token(e)))
                .collect(),
            open_end: self.lines.range(paren.span.open()).end,
            close_start: self.lines.range(paren.span.close()).start,
        });
    }
}

impl<'ast> Visit<'ast> for Calls<'_> {
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        let parse = syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated;
        if let Ok(args) = m.parse_body_with(parse) {
            for e in &args {
                self.visit_expr(e);
            }
        }
    }

    fn visit_expr_call(&mut self, c: &'ast ExprCall) {
        if self.found.is_none()
            && let Expr::Path(p) = &*c.func
            && within(&self.at, &self.lines.range(p.span()))
        {
            self.record(&c.args, &c.paren_token);
        }
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast ExprMethodCall) {
        if self.found.is_none() && within(&self.at, &self.lines.range(m.method.span())) {
            self.record(&m.args, &m.paren_token);
        }
        visit::visit_expr_method_call(self, m);
    }
}

/// E0061 at a call with one argument too many: the token name goes.
fn extra_argument(d: &Diag, file: &syn::File, lines: &Lines<'_>) -> Outcome {
    // a call that lacks arguments is the `blocking` rule's
    match arities(&d.message) {
        Some((takes, given)) if given == takes + 1 => {}
        _ => return Outcome::Skip,
    }
    let mut c = Calls {
        lines,
        at: d.byte_start..d.byte_end,
        found: None,
    };
    c.visit_file(file);
    let Some(args) = c.found else {
        return Outcome::Report("the call is not in the file's syntax".into());
    };
    let tokens: Vec<usize> = args
        .items
        .iter()
        .enumerate()
        .filter_map(|(i, (_, token))| token.then_some(i))
        .collect();
    let [i] = tokens[..] else {
        return Outcome::Report(
            "the call has an extra argument, and not exactly one argument is a token name: fix it by hand"
                .into(),
        );
    };
    let ranges: Vec<Range<usize>> = args.items.iter().map(|(r, _)| r.clone()).collect();
    Outcome::Edit(vec![delete(
        d,
        removal(&ranges, i, args.open_end, args.close_start),
    )])
}
